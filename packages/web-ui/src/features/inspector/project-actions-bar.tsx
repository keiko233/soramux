// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  ProjectKind,
  type AccountFailoverPolicy,
  type Project,
  type ProjectActionState,
} from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import { describeConnectError } from "../../api/errors";
import {
  useAddProjectRepository,
  useApproveProjectConfig,
  useHandoffToWorktree,
  useRemoveProjectRepository,
  useRunProjectAction,
  useStopProjectAction,
} from "../../api/multi-repo-and-failover";
import { useSession } from "../../api/sessions";
import { useProjects, useReadFile } from "../../api/workspace";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";

export interface ParsedProjectAction {
  readonly actionId: string;
  readonly label: string;
  readonly commandPreview: string;
  readonly cwd?: string | undefined;
}

export interface EffectiveFailoverPolicy {
  readonly providerId: string;
  readonly autoSwitchOnRateLimit: boolean;
  readonly fallbackProfileIds: readonly string[];
  readonly proactiveThresholdPercent: number;
  readonly autoResumeOnReset: boolean;
}

const ACTION_SECTION_RE = /^\[\s*actions\.([a-z0-9][a-z0-9._-]{0,63})\s*\]$/i;
const ANY_SECTION_RE = /^\[\s*[^\]]+\s*\]$/;

function stripInlineTomlComment(line: string): string {
  let inSingle = false;
  let inDouble = false;
  let escaped = false;
  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (escaped) {
      escaped = false;
      continue;
    }
    if (ch === "\\" && inDouble) {
      escaped = true;
      continue;
    }
    if (ch === "'" && !inDouble) {
      inSingle = !inSingle;
      continue;
    }
    if (ch === '"' && !inSingle) {
      inDouble = !inDouble;
      continue;
    }
    if (ch === "#" && !inSingle && !inDouble) {
      return line.slice(0, i).trim();
    }
  }
  return line.trim();
}

function unquoteTomlScalar(raw: string): string {
  const trimmed = raw.trim();
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    return trimmed.slice(1, -1);
  }
  return trimmed;
}

/**
 * Extracts `[actions.<id>]` descriptors from a checked-in `soramux.toml` document so the
 * inspector can render 1-click Run/Stop controls without running untrusted shell code.
 */
export function parseSoramuxTomlActions(rawToml: string): readonly ParsedProjectAction[] {
  const actions = new Map<string, { label?: string; commandPreview?: string; cwd?: string }>();
  let currentId: string | undefined;

  for (const rawLine of rawToml.split(/\r?\n/)) {
    const line = stripInlineTomlComment(rawLine);
    if (line.length === 0) {
      continue;
    }
    const actionMatch = ACTION_SECTION_RE.exec(line);
    if (actionMatch !== null) {
      const id = actionMatch[1];
      if (id !== undefined) {
        currentId = id;
        if (!actions.has(id)) {
          actions.set(id, {});
        }
      }
      continue;
    }
    if (ANY_SECTION_RE.test(line)) {
      currentId = undefined;
      continue;
    }
    if (currentId === undefined) {
      continue;
    }
    const eqIndex = line.indexOf("=");
    if (eqIndex <= 0) {
      continue;
    }
    const key = line.slice(0, eqIndex).trim();
    const rawVal = line.slice(eqIndex + 1).trim();
    const target = actions.get(currentId);
    if (target === undefined) {
      continue;
    }
    if (key === "label") {
      target.label = unquoteTomlScalar(rawVal);
    } else if (key === "cwd") {
      target.cwd = unquoteTomlScalar(rawVal);
    } else if (key === "command") {
      if (rawVal.startsWith("[") && rawVal.endsWith("]")) {
        const inner = rawVal
          .slice(1, -1)
          .split(",")
          .map((part) => unquoteTomlScalar(part))
          .filter((part) => part.length > 0);
        target.commandPreview = inner.join(" ");
      } else {
        target.commandPreview = unquoteTomlScalar(rawVal);
      }
    }
  }

  const out: ParsedProjectAction[] = [];
  for (const [actionId, entry] of actions) {
    if (entry.commandPreview === undefined || entry.commandPreview.length === 0) {
      continue;
    }
    out.push({
      actionId,
      label: entry.label && entry.label.length > 0 ? entry.label : actionId,
      commandPreview: entry.commandPreview,
      cwd: entry.cwd,
    });
  }
  return out;
}

/** Extracts the `.worktree/<slug>` segment from a session's `workingDir`, if present. */
export function extractWorktreeSlugFromPath(workingDir: string): string | undefined {
  const normalized = workingDir.replaceAll("\\", "/");
  const marker = "/.worktree/";
  const idx = normalized.indexOf(marker);
  if (idx < 0) {
    return undefined;
  }
  const rest = normalized.slice(idx + marker.length);
  const slug = rest.split("/")[0]?.trim() ?? "";
  return slug.length > 0 && slug !== ".shared-target" ? slug : undefined;
}

/** Builds a clean default worktree handoff branch suggestion for a primary-checkout session. */
export function defaultHandoffBranchName(sessionId: string, currentBranch: string): string {
  const trimmed = currentBranch.trim();
  if (trimmed.length > 0 && trimmed !== "main" && trimmed !== "master" && trimmed !== "HEAD") {
    return trimmed.startsWith("smux/") ? trimmed : `smux/${trimmed}`;
  }
  const suffix = sessionId
    .replace(/[^a-z0-9]/gi, "")
    .slice(-6)
    .toLowerCase();
  return `smux/handoff-${suffix.length > 0 ? suffix : "work"}`;
}

/**
 * Resolves the effective quota failover policy for `providerId`, falling back to `"*"` or
 * safe opt-in defaults when unconfigured.
 */
export function resolveEffectiveFailoverPolicy(
  policies: readonly AccountFailoverPolicy[],
  providerId: string,
): EffectiveFailoverPolicy {
  const exact = policies.find((item) => item.providerId === providerId);
  if (exact !== undefined) {
    return {
      providerId,
      autoSwitchOnRateLimit: exact.autoSwitchOnRateLimit,
      fallbackProfileIds: exact.fallbackProfileIds,
      proactiveThresholdPercent: exact.proactiveThresholdPercent,
      autoResumeOnReset: exact.autoResumeOnReset,
    };
  }
  const wildcard = policies.find((item) => item.providerId === "*");
  if (wildcard !== undefined && providerId === "*") {
    return {
      providerId: "*",
      autoSwitchOnRateLimit: wildcard.autoSwitchOnRateLimit,
      fallbackProfileIds: wildcard.fallbackProfileIds,
      proactiveThresholdPercent: wildcard.proactiveThresholdPercent,
      autoResumeOnReset: wildcard.autoResumeOnReset,
    };
  }
  return {
    providerId,
    autoSwitchOnRateLimit: wildcard?.autoSwitchOnRateLimit ?? false,
    fallbackProfileIds: [],
    proactiveThresholdPercent: wildcard?.proactiveThresholdPercent ?? 0,
    autoResumeOnReset: wildcard?.autoResumeOnReset ?? true,
  };
}

/** Moves `profileId` one slot earlier in `orderedIds` (or to the front if absent). */
export function promoteFallbackProfile(orderedIds: readonly string[], profileId: string): string[] {
  const unique = orderedIds.filter(
    (id, index) => id.length > 0 && orderedIds.indexOf(id) === index,
  );
  const idx = unique.indexOf(profileId);
  if (idx === -1) {
    return [profileId, ...unique];
  }
  if (idx === 0) {
    return unique;
  }
  const copy = [...unique];
  const prev = copy[idx - 1];
  if (prev !== undefined) {
    copy[idx - 1] = profileId;
    copy[idx] = prev;
  }
  return copy;
}

function findSessionProject(
  projects: readonly Project[],
  projectId: string | undefined,
  workingDir: string | undefined,
): Project | undefined {
  if (projectId !== undefined && projectId.length > 0) {
    const matched = projects.find((item) => item.projectId === projectId);
    if (matched !== undefined) {
      return matched;
    }
  }
  if (workingDir === undefined || workingDir.length === 0) {
    return undefined;
  }
  return projects.find(
    (item) => workingDir === item.repoRoot || workingDir.startsWith(`${item.repoRoot}/`),
  );
}

function projectKindLabel(kind: ProjectKind): string {
  switch (kind) {
    case ProjectKind.MULTI_REPO_DIR:
      return m.spec04_kind_multi_dir();
    case ProjectKind.WORKSPACE:
      return m.spec04_kind_workspace();
    default:
      return m.spec04_kind_single();
  }
}

export function ProjectActionsBar({ sessionId }: { readonly sessionId: string }) {
  const session = useSession(sessionId);
  const projects = useProjects();
  const tomlFile = useReadFile(sessionId, "soramux.toml", {
    maxBytes: 65_536,
    enabled: sessionId.length > 0,
  });

  const addRepo = useAddProjectRepository();
  const removeRepo = useRemoveProjectRepository();
  const approveConfig = useApproveProjectConfig();
  const runAction = useRunProjectAction();
  const stopAction = useStopProjectAction();
  const handoff = useHandoffToWorktree();

  const [showAddRepo, setShowAddRepo] = useState(false);
  const [repoAlias, setRepoAlias] = useState("");
  const [repoRootInput, setRepoRootInput] = useState("");
  const [branchInput, setBranchInput] = useState("");
  const [actionStates, setActionStates] = useState<Record<string, ProjectActionState>>({});

  const project = useMemo(
    () =>
      findSessionProject(
        projects.data?.projects ?? [],
        session.data?.projectId,
        session.data?.workingDir,
      ),
    [projects.data?.projects, session.data?.projectId, session.data?.workingDir],
  );

  const parsedActions = useMemo(() => {
    const rawBytes = tomlFile.data?.content;
    if (rawBytes === undefined || rawBytes.byteLength === 0) {
      return [];
    }
    const decoded = new TextDecoder().decode(rawBytes);
    return parseSoramuxTomlActions(decoded);
  }, [tomlFile.data?.content]);

  const isWorktree = session.data?.isWorktree ?? false;
  const worktreeSlug = extractWorktreeSlugFromPath(session.data?.workingDir ?? "");
  const suggestedBranch = defaultHandoffBranchName(sessionId, session.data?.gitBranch ?? "");
  const configUnapproved = project?.configApprovalRequired === true;
  const shortSha = (project?.unapprovedConfigSha256 ?? "").slice(0, 12);

  const activeError =
    addRepo.error ??
    removeRepo.error ??
    approveConfig.error ??
    runAction.error ??
    stopAction.error ??
    handoff.error;

  return (
    <div className="flex flex-col gap-3 bg-card p-4">
      {project !== undefined ? (
        <div className="flex flex-col gap-2">
          <div className="flex items-center justify-between gap-2">
            <div className="flex min-w-0 items-center gap-1.5">
              <span className="truncate text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.spec04_repos_heading()}
              </span>
              <Badge variant="muted">{projectKindLabel(project.kind)}</Badge>
            </div>
            <Button
              variant="ghost"
              size="xs"
              onClick={() => {
                setShowAddRepo((prev) => !prev);
              }}
            >
              + {m.spec04_add_repo_toggle()}
            </Button>
          </div>

          {project.repositories.length > 0 ? (
            <div className="flex flex-wrap items-center gap-1.5">
              {project.repositories.map((repo) => (
                <span
                  key={repo.alias}
                  className="inline-flex items-center gap-1 bg-s2 px-2 py-0.5 text-[11px] text-tx"
                  title={repo.repoRoot}
                >
                  <span className="font-mono font-medium">{repo.alias}</span>
                  {repo.defaultBranch.length > 0 ? (
                    <span className="text-tx3">({repo.defaultBranch})</span>
                  ) : null}
                  {project.kind === ProjectKind.WORKSPACE ? (
                    <button
                      type="button"
                      aria-label={m.spec04_remove_repo_aria({ alias: repo.alias })}
                      disabled={removeRepo.isPending}
                      onClick={() => {
                        void removeRepo
                          .mutateAsync({ projectId: project.projectId, alias: repo.alias })
                          .catch(() => undefined);
                      }}
                      className="ml-0.5 text-tx3 hover:text-err"
                    >
                      ×
                    </button>
                  ) : null}
                </span>
              ))}
            </div>
          ) : null}

          {showAddRepo ? (
            <div className="flex flex-col gap-1.5 bg-s1 p-2">
              <div className="flex items-center gap-1.5">
                <Input
                  value={repoAlias}
                  onChange={(event) => {
                    setRepoAlias(event.target.value);
                  }}
                  placeholder={m.spec04_add_repo_alias_placeholder()}
                  className="w-28 shrink-0 font-mono text-xs"
                />
                <Input
                  value={repoRootInput}
                  onChange={(event) => {
                    setRepoRootInput(event.target.value);
                  }}
                  placeholder={m.spec04_add_repo_path_placeholder()}
                  className="flex-1 font-mono text-xs"
                />
                <Button
                  variant="primary"
                  size="sm"
                  disabled={
                    addRepo.isPending ||
                    repoAlias.trim().length === 0 ||
                    repoRootInput.trim().length === 0
                  }
                  onClick={() => {
                    void addRepo
                      .mutateAsync({
                        projectId: project.projectId,
                        alias: repoAlias.trim(),
                        repoRoot: repoRootInput.trim(),
                      })
                      .then(() => {
                        setRepoAlias("");
                        setRepoRootInput("");
                        setShowAddRepo(false);
                      })
                      .catch(() => undefined);
                  }}
                >
                  {m.spec04_add_repo_submit()}
                </Button>
              </div>
            </div>
          ) : null}
        </div>
      ) : null}

      {project !== undefined && configUnapproved ? (
        <div className="flex flex-col gap-2 bg-s1 p-3">
          <div className="flex items-center justify-between gap-2">
            <span className="text-xs font-semibold text-warning">{m.spec04_tofu_title()}</span>
            <Button
              variant="primary"
              size="xs"
              disabled={approveConfig.isPending}
              onClick={() => {
                void approveConfig
                  .mutateAsync({
                    projectId: project.projectId,
                    expectedSha256: project.unapprovedConfigSha256,
                  })
                  .catch(() => undefined);
              }}
            >
              {m.spec04_tofu_approve()}
            </Button>
          </div>
          <p className="text-[11px] leading-4 text-tx2">
            {m.spec04_tofu_desc({ sha: shortSha.length > 0 ? shortSha : "pending" })}
          </p>
        </div>
      ) : null}

      <div className="flex flex-col gap-1.5">
        <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
          {m.spec04_actions_heading()}
        </span>
        {parsedActions.length > 0 ? (
          <div className="flex flex-col gap-1.5">
            {parsedActions.map((action) => {
              const state = actionStates[action.actionId];
              const running = state?.running === true;
              return (
                <div
                  key={action.actionId}
                  className="flex items-center justify-between gap-2 bg-s1 px-2.5 py-1.5"
                >
                  <div className="flex min-w-0 flex-col">
                    <div className="flex items-center gap-1.5">
                      <span className="truncate text-xs font-medium text-tx">{action.label}</span>
                      {running ? (
                        <Badge variant="success">{m.spec04_action_running()}</Badge>
                      ) : state?.lastExitCode === undefined ? null : (
                        <Badge variant={state.lastExitCode === 0 ? "muted" : "warning"}>
                          {m.spec04_action_exit_code({ code: String(state.lastExitCode) })}
                        </Badge>
                      )}
                    </div>
                    <span className="truncate font-mono text-[11px] text-tx3">
                      {action.commandPreview}
                    </span>
                  </div>
                  {running ? (
                    <Button
                      variant="destructive"
                      size="xs"
                      disabled={stopAction.isPending}
                      onClick={() => {
                        void stopAction
                          .mutateAsync({ sessionId, actionId: action.actionId })
                          .then((next) => {
                            setActionStates((prev) => ({ ...prev, [action.actionId]: next }));
                          })
                          .catch(() => undefined);
                      }}
                    >
                      {m.spec04_action_stop()}
                    </Button>
                  ) : (
                    <Button
                      variant="secondary"
                      size="xs"
                      disabled={runAction.isPending || configUnapproved}
                      onClick={() => {
                        void runAction
                          .mutateAsync({ sessionId, actionId: action.actionId })
                          .then((next) => {
                            setActionStates((prev) => ({ ...prev, [action.actionId]: next }));
                          })
                          .catch(() => undefined);
                      }}
                    >
                      {m.spec04_action_run()}
                    </Button>
                  )}
                </div>
              );
            })}
          </div>
        ) : (
          <p className="text-xs text-tx3">{m.spec04_actions_empty()}</p>
        )}
      </div>

      <div className="h-px bg-background" />

      <div className="flex flex-col gap-2">
        <div className="flex items-center justify-between gap-2">
          <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
            {m.spec04_handoff_heading()}
          </span>
          <Badge variant={isWorktree ? "ac" : "muted"}>
            {isWorktree
              ? `${m.spec04_handoff_in_worktree()}${worktreeSlug ? ` · ${worktreeSlug}` : ""}`
              : m.spec04_handoff_in_checkout()}
          </Badge>
        </div>
        <div className="flex items-center gap-1.5">
          {isWorktree ? null : (
            <Input
              value={branchInput}
              onChange={(event) => {
                setBranchInput(event.target.value);
              }}
              placeholder={suggestedBranch || m.spec04_handoff_branch_placeholder()}
              className="flex-1 font-mono text-xs"
            />
          )}
          <Button
            variant={isWorktree ? "secondary" : "primary"}
            size="sm"
            disabled={handoff.isPending || session.data === undefined}
            onClick={() => {
              const targetToWorktree = !isWorktree;
              const targetBranch = targetToWorktree ? branchInput.trim() || suggestedBranch : "";
              void handoff
                .mutateAsync({
                  sessionId,
                  toWorktree: targetToWorktree,
                  branchName: targetBranch,
                })
                .then(() => {
                  setBranchInput("");
                })
                .catch(() => undefined);
            }}
          >
            {isWorktree ? m.spec04_handoff_to_local() : m.spec04_handoff_to_worktree()}
          </Button>
        </div>
      </div>

      {activeError ? (
        <p className="text-[11px] text-err">{describeConnectError(activeError)}</p>
      ) : null}
    </div>
  );
}
