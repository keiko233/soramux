// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AutomationBotSchema,
  RaceContenderSpecSchema,
  RuntimeKind,
  RuntimeMode,
  TaskSpecSchema,
  TaskTicketSchema,
  TaskTicketState,
  TriggerKind,
  type AutomationBot,
  type ExternalIssue,
  type TaskSpec,
} from "@soramux/proto-ts";
import { useState } from "react";
import BotIcon from "~icons/solar/bot-linear";
import CheckIcon from "~icons/solar/check-linear";
import CodeSquare from "~icons/solar/code-square-linear";
import ExternalLink from "~icons/solar/square-arrow-right-up-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Trash from "~icons/solar/trash-bin-trash-linear";
import {
  useAutomationBots,
  useAutomationRuns,
  useBotMemoryFiles,
  useDeleteBot,
  useExecuteTaskSpec,
  useProjectIssues,
  useRaceGroups,
  useSelectRaceWinner,
  useSetSessionPrWatch,
  useStartRace,
  useStartSessionFromIssue,
  useTaskSpecs,
  useTriggerBotNow,
  useUpdateBotMemoryFiles,
  useUpsertBot,
  useUpsertTaskSpec,
} from "../../api/automations-and-specs";
import { describeConnectError } from "../../api/errors";
import { useProjects } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { Input } from "../../components/ui/input";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Switch } from "../../components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../components/ui/tabs";
import { Textarea } from "../../components/ui/textarea";
import { m } from "../../paraglide/messages.js";
import {
  SettingsCard,
  SettingsCardHeader,
  SettingsRow,
  SettingsTableHead,
  SettingsTableRow,
  StatusPill,
} from "../settings/settings-panel";
import {
  analyzeTicketDag,
  deriveIssueWorktreeBranch,
  describeCronExpression,
  isHostFullAccessBlocked,
  rankRaceContenders,
  suggestCrossProviderReviewer,
  type CronPreview,
  type DagTicketInput,
  type RankedRaceContender,
  type TicketDagAnalysis,
  type TicketReadiness,
} from "./automation-logic";

const MAX_MEMORY_BYTES = 65_536;
const KNOWN_PROVIDERS = ["claude_code", "codex", "antigravity", "opencode"] as const;

interface AutomationsHubPageProps {
  readonly projectId: string;
  readonly onProjectChange: (projectId: string) => void;
}

interface DraftTicketRow {
  readonly ticketId: string;
  readonly title: string;
  readonly description: string;
  readonly dependsOnCsv: string;
  readonly assignedProviderId: string;
  readonly assignedModelId: string;
  readonly reviewerProviderId: string;
  readonly state: TaskTicketState;
}

interface DraftContenderRow {
  readonly providerId: string;
  readonly modelId: string;
  readonly reasoningEffort: string;
}

function formatUnixMs(ms: bigint): string {
  if (ms <= 0n) {
    return "—";
  }
  return new Date(Number(ms)).toLocaleString();
}

function formatDurationMs(ms: bigint): string {
  if (ms <= 0n) {
    return "—";
  }
  const seconds = Number(ms) / 1000;
  return seconds >= 60
    ? `${Math.floor(seconds / 60)}m ${Math.round(seconds % 60)}s`
    : `${seconds.toFixed(1)}s`;
}

function readinessTone(
  readiness: TicketReadiness | undefined,
): "ok" | "warn" | "err" | "info" | "idle" {
  switch (readiness) {
    case "completed":
      return "ok";
    case "ready":
      return "info";
    case "active":
      return "warn";
    case "failed":
      return "err";
    default:
      return "idle";
  }
}

export function AutomationsHubPage({ projectId, onProjectChange }: AutomationsHubPageProps) {
  const projects = useProjects();
  const projectList = projects.data?.projects ?? [];
  const effectiveProjectId = projectId.length > 0 ? projectId : (projectList[0]?.projectId ?? "");

  return (
    <section className="flex flex-col gap-6">
      <SettingsCard className="flex flex-wrap items-center justify-between gap-3 p-4">
        <div className="flex flex-col gap-0.5">
          <span className="text-[13px] font-semibold text-foreground">
            {m.spec05_automation_anchor()}
          </span>
          <span className="text-[12px] text-tx3">{m.spec05_page_description()}</span>
        </div>
        <Select value={effectiveProjectId} onValueChange={onProjectChange}>
          <SelectTrigger aria-label={m.spec05_project_placeholder()} className="h-7 w-[260px]">
            <SelectValue placeholder={m.spec05_project_placeholder()} />
          </SelectTrigger>
          <SelectContent>
            {projectList.map((project) => (
              <SelectItem key={project.projectId} value={project.projectId}>
                {project.name}
              </SelectItem>
            ))}
          </SelectContent>
        </Select>
      </SettingsCard>

      <Tabs defaultValue="bots" className="w-full">
        <TabsList className="w-full justify-start">
          <TabsTrigger value="bots">{m.spec05_tab_bots()}</TabsTrigger>
          <TabsTrigger value="issues">{m.spec05_tab_issues()}</TabsTrigger>
          <TabsTrigger value="specs">{m.spec05_tab_specs()}</TabsTrigger>
          <TabsTrigger value="race">{m.spec05_tab_race()}</TabsTrigger>
        </TabsList>

        <TabsContent value="bots" className="mt-4">
          <BotsTab projectId={effectiveProjectId} />
        </TabsContent>
        <TabsContent value="issues" className="mt-4">
          <IssuesAndPrWatchTab projectId={effectiveProjectId} />
        </TabsContent>
        <TabsContent value="specs" className="mt-4">
          <SharedSpecsTab projectId={effectiveProjectId} />
        </TabsContent>
        <TabsContent value="race" className="mt-4">
          <RaceModeTab projectId={effectiveProjectId} />
        </TabsContent>
      </Tabs>
    </section>
  );
}

// ---------------------------------------------------------------------------------------------
// Tab 1: Autonomous Bots (Cron + HMAC Webhooks + SOUL.md / MEMORY.md + Runs)
// ---------------------------------------------------------------------------------------------

function BotsTab({ projectId }: { readonly projectId: string }) {
  const botsQuery = useAutomationBots(projectId);
  const runsQuery = useAutomationRuns("", 20);
  const upsertBot = useUpsertBot();
  const deleteBot = useDeleteBot();
  const triggerBot = useTriggerBotNow();

  const [name, setName] = useState("Nightly CI Triage");
  const [slug, setSlug] = useState("nightly-ci-triage");
  const [providerId, setProviderId] = useState("claude_code");
  const [modelId, setModelId] = useState("");
  const [triggerKind, setTriggerKind] = useState<TriggerKind>(TriggerKind.CRON);
  const [cronExpr, setCronExpr] = useState("0 9 * * 1-5");
  const [timezone, setTimezone] = useState("UTC");
  const [runtimeKind, setRuntimeKind] = useState<RuntimeKind>(RuntimeKind.PODMAN);
  const [runtimeMode, setRuntimeMode] = useState<RuntimeMode>(RuntimeMode.AUTO);
  const [concurrencyPolicy, setConcurrencyPolicy] = useState("skip_if_running");
  const [webhookSecret, setWebhookSecret] = useState("");
  const [promptTemplate, setPromptTemplate] = useState(
    "Audit failing checks, summarize root causes, and propose minimal fixes.",
  );
  const [createWorktree, setCreateWorktree] = useState(true);
  const [selectedMemoryBotId, setSelectedMemoryBotId] = useState<string | undefined>(undefined);

  const cronPreview: CronPreview = describeCronExpression(cronExpr, timezone);
  const hostGuardBlocked = isHostFullAccessBlocked(runtimeKind, runtimeMode);
  const cronInvalid = triggerKind === TriggerKind.CRON && !cronPreview.valid;

  const handleSaveBot = async () => {
    if (hostGuardBlocked || cronInvalid || name.trim().length === 0) {
      return;
    }
    const bot = create(AutomationBotSchema, {
      slug: slug.trim(),
      name: name.trim(),
      projectId,
      providerId,
      modelId: modelId.trim(),
      runtimeKind,
      runtimeMode,
      triggerKind,
      cronExpr: cronExpr.trim(),
      timezone: timezone.trim() || "UTC",
      promptTemplate: promptTemplate.trim(),
      createWorktree,
      enabled: true,
      concurrencyPolicy,
    });
    await upsertBot.mutateAsync({ bot, webhookSecret }).catch(() => undefined);
    setWebhookSecret("");
  };

  const handleToggleBot = async (bot: AutomationBot, enabled: boolean) => {
    const next = create(AutomationBotSchema, { ...bot, enabled });
    await upsertBot.mutateAsync({ bot: next, webhookSecret: "" }).catch(() => undefined);
  };

  return (
    <div className="flex flex-col gap-6">
      <SettingsCard>
        <SettingsCardHeader
          title={m.spec05_bots_create_title()}
          action={
            <Button
              type="button"
              size="sm"
              variant="primary"
              disabled={
                upsertBot.isPending || hostGuardBlocked || cronInvalid || name.trim().length === 0
              }
              onClick={() => void handleSaveBot()}
            >
              {upsertBot.isPending ? <Loader2 className="size-3.5 animate-spin" /> : <BotIcon />}
              {m.spec05_bots_save()}
            </Button>
          }
        />
        <div>
          <SettingsRow label="Name & Slug">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Input
                value={name}
                onChange={(e) => setName(e.target.value)}
                placeholder="Bot display name"
              />
              <Input
                value={slug}
                onChange={(e) => setSlug(e.target.value)}
                placeholder="bot-slug"
              />
            </div>
          </SettingsRow>

          <SettingsRow label="Agent & Model">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
              <Select value={providerId} onValueChange={setProviderId}>
                <SelectTrigger className="h-7">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {KNOWN_PROVIDERS.map((pid) => (
                    <SelectItem key={pid} value={pid}>
                      {pid}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <Input
                value={modelId}
                onChange={(e) => setModelId(e.target.value)}
                placeholder="Model override (optional)"
              />
            </div>
          </SettingsRow>

          <SettingsRow label="Runtime & Guard">
            <div className="flex flex-col gap-1.5">
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
                <Select
                  value={String(runtimeKind)}
                  onValueChange={(val) => setRuntimeKind(Number(val) as RuntimeKind)}
                >
                  <SelectTrigger className="h-7">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={String(RuntimeKind.PODMAN)}>Podman (Isolated)</SelectItem>
                    <SelectItem value={String(RuntimeKind.DOCKER)}>Docker (Isolated)</SelectItem>
                    <SelectItem value={String(RuntimeKind.HOST)}>Host (Bare-metal)</SelectItem>
                  </SelectContent>
                </Select>
                <Select
                  value={String(runtimeMode)}
                  onValueChange={(val) => setRuntimeMode(Number(val) as RuntimeMode)}
                >
                  <SelectTrigger className="h-7">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={String(RuntimeMode.APPROVAL_REQUIRED)}>
                      Approval Required
                    </SelectItem>
                    <SelectItem value={String(RuntimeMode.AUTO_ACCEPT_EDITS)}>
                      Auto-Accept Edits
                    </SelectItem>
                    <SelectItem value={String(RuntimeMode.AUTO)}>
                      Auto (Workdir Confined)
                    </SelectItem>
                    <SelectItem value={String(RuntimeMode.FULL_ACCESS)}>Full Access</SelectItem>
                  </SelectContent>
                </Select>
              </div>
              {hostGuardBlocked ? (
                <p className="text-xs text-err">{m.spec05_bots_host_guard_error()}</p>
              ) : null}
            </div>
          </SettingsRow>

          <SettingsRow label="Trigger & Schedule">
            <div className="flex flex-col gap-2">
              <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                <Select
                  value={String(triggerKind)}
                  onValueChange={(val) => setTriggerKind(Number(val) as TriggerKind)}
                >
                  <SelectTrigger className="h-7">
                    <SelectValue />
                  </SelectTrigger>
                  <SelectContent>
                    <SelectItem value={String(TriggerKind.CRON)}>Cron Schedule (jiff)</SelectItem>
                    <SelectItem value={String(TriggerKind.WEBHOOK)}>
                      Inbound HMAC Webhook
                    </SelectItem>
                    <SelectItem value={String(TriggerKind.MANUAL)}>Manual Only</SelectItem>
                  </SelectContent>
                </Select>
                <Input
                  value={cronExpr}
                  onChange={(e) => setCronExpr(e.target.value)}
                  placeholder="0 9 * * 1-5"
                />
                <Input
                  value={timezone}
                  onChange={(e) => setTimezone(e.target.value)}
                  placeholder="UTC / America/Los_Angeles"
                />
              </div>
              <span className={cronPreview.valid ? "text-xs text-ok" : "text-xs text-err"}>
                {cronPreview.summary}
              </span>
            </div>
          </SettingsRow>

          <SettingsRow label="Webhook & Policy">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
              <Input
                type="password"
                value={webhookSecret}
                onChange={(e) => setWebhookSecret(e.target.value)}
                placeholder="HMAC secret (sealed, optional)"
              />
              <Select value={concurrencyPolicy} onValueChange={setConcurrencyPolicy}>
                <SelectTrigger className="h-7">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="skip_if_running">Skip if running</SelectItem>
                  <SelectItem value="queue">Queue</SelectItem>
                  <SelectItem value="parallel_worktree">Parallel worktree</SelectItem>
                </SelectContent>
              </Select>
              <label className="flex items-center gap-2 text-xs text-tx2">
                <Switch checked={createWorktree} onCheckedChange={setCreateWorktree} />
                Isolated `.worktree/`
              </label>
            </div>
          </SettingsRow>

          <SettingsRow label="Prompt Template">
            <Textarea
              rows={3}
              value={promptTemplate}
              onChange={(e) => setPromptTemplate(e.target.value)}
            />
          </SettingsRow>
        </div>
        {upsertBot.isError ? (
          <p className="px-4 py-2 text-xs text-err">{describeConnectError(upsertBot.error)}</p>
        ) : null}
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader title={m.spec05_tab_bots()} />
        <SettingsTableHead className="grid-cols-[minmax(0,1.4fr)_minmax(0,1.2fr)_120px_220px]">
          <span>Bot</span>
          <span>Schedule / Trigger</span>
          <span>Next Run</span>
          <span>Actions</span>
        </SettingsTableHead>
        {(botsQuery.data?.bots ?? []).map((bot) => (
          <SettingsTableRow
            key={bot.botId}
            className="grid-cols-[minmax(0,1.4fr)_minmax(0,1.2fr)_120px_220px]"
          >
            <div className="flex min-w-0 flex-col">
              <span className="truncate font-medium text-foreground">{bot.name}</span>
              <span className="truncate font-mono text-[11px] text-tx3">
                {bot.slug} · {bot.providerId || "default"}
              </span>
            </div>
            <span className="truncate font-mono text-xs text-tx2">
              {bot.triggerKind === TriggerKind.CRON
                ? `${bot.cronExpr} (${bot.timezone})`
                : TriggerKind[bot.triggerKind]}
            </span>
            <span className="text-xs text-tx3">{formatUnixMs(bot.nextRunUnixMs)}</span>
            <div className="flex flex-wrap items-center gap-1.5">
              <Switch
                checked={bot.enabled}
                onCheckedChange={(checked) => void handleToggleBot(bot, checked)}
              />
              <Button
                type="button"
                size="xs"
                variant="primary"
                disabled={triggerBot.isPending}
                onClick={() =>
                  void triggerBot
                    .mutateAsync({ botId: bot.botId, promptOverride: "" })
                    .catch(() => undefined)
                }
              >
                {m.spec05_bots_trigger_now()}
              </Button>
              <Button
                type="button"
                size="xs"
                variant="secondary"
                onClick={() => setSelectedMemoryBotId(bot.botId)}
              >
                {m.spec05_bots_edit_memory()}
              </Button>
              <Button
                type="button"
                size="icon-xs"
                variant="destructive"
                aria-label="Delete bot"
                onClick={() =>
                  void deleteBot.mutateAsync({ botId: bot.botId }).catch(() => undefined)
                }
              >
                <Trash />
              </Button>
            </div>
          </SettingsTableRow>
        ))}
      </SettingsCard>

      {selectedMemoryBotId !== undefined ? (
        <BotMemoryEditorCard
          key={selectedMemoryBotId}
          botId={selectedMemoryBotId}
          onClose={() => setSelectedMemoryBotId(undefined)}
        />
      ) : null}

      <SettingsCard>
        <SettingsCardHeader title={m.spec05_bots_runs_title()} />
        <SettingsTableHead className="grid-cols-[120px_110px_160px_minmax(0,1fr)]">
          <span>Run</span>
          <span>Status</span>
          <span>Started</span>
          <span>Summary</span>
        </SettingsTableHead>
        {(runsQuery.data?.runs ?? []).map((run) => (
          <SettingsTableRow key={run.runId} className="grid-cols-[120px_110px_160px_minmax(0,1fr)]">
            <span className="truncate font-mono text-xs text-tx2">{run.runId.slice(-10)}</span>
            <StatusPill
              tone={
                run.status === "completed"
                  ? "ok"
                  : run.status === "failed"
                    ? "err"
                    : run.status === "running"
                      ? "info"
                      : "warn"
              }
            >
              {run.status}
            </StatusPill>
            <span className="text-xs text-tx3">{formatUnixMs(run.startedUnixMs)}</span>
            <span className="truncate text-xs text-tx2">{run.summary || run.sessionId || "—"}</span>
          </SettingsTableRow>
        ))}
      </SettingsCard>
    </div>
  );
}

function BotMemoryEditorCard({
  botId,
  onClose,
}: {
  readonly botId: string;
  readonly onClose: () => void;
}) {
  const filesQuery = useBotMemoryFiles(botId);
  const updateFiles = useUpdateBotMemoryFiles();
  const [soulDraft, setSoulDraft] = useState<string | undefined>(undefined);
  const [memoryDraft, setMemoryDraft] = useState<string | undefined>(undefined);

  const soul = soulDraft ?? filesQuery.data?.soulMarkdown ?? "";
  const memory = memoryDraft ?? filesQuery.data?.memoryMarkdown ?? "";

  const soulBytes = new TextEncoder().encode(soul).length;
  const memoryBytes = new TextEncoder().encode(memory).length;
  const overLimit = soulBytes > MAX_MEMORY_BYTES || memoryBytes > MAX_MEMORY_BYTES;

  const handleSave = async () => {
    if (overLimit) {
      return;
    }
    await updateFiles
      .mutateAsync({
        botId,
        soulMarkdown: soul,
        memoryMarkdown: memory,
      })
      .catch(() => undefined);
  };

  return (
    <SettingsCard>
      <SettingsCardHeader
        title={`SOUL.md & MEMORY.md (${botId})`}
        description="Injected into autonomous bot runs (64 KiB max per file)."
        action={
          <div className="flex items-center gap-2">
            <Button
              type="button"
              size="sm"
              variant="primary"
              disabled={overLimit || updateFiles.isPending}
              onClick={() => void handleSave()}
            >
              <CheckIcon />
              Save Memory
            </Button>
            <Button type="button" size="sm" variant="ghost" onClick={onClose}>
              Close
            </Button>
          </div>
        }
      />
      <div className="grid grid-cols-1 gap-4 p-4 md:grid-cols-2">
        <div className="flex flex-col gap-1.5">
          <span className="font-mono text-xs text-tx2">
            SOUL.md ({soulBytes} / {MAX_MEMORY_BYTES} B)
          </span>
          <Textarea rows={8} value={soul} onChange={(e) => setSoulDraft(e.target.value)} />
        </div>
        <div className="flex flex-col gap-1.5">
          <span className="font-mono text-xs text-tx2">
            MEMORY.md ({memoryBytes} / {MAX_MEMORY_BYTES} B)
          </span>
          <Textarea rows={8} value={memory} onChange={(e) => setMemoryDraft(e.target.value)} />
        </div>
      </div>
    </SettingsCard>
  );
}

// ---------------------------------------------------------------------------------------------
// Tab 2: Unified Issue Hub & PR CI Failure Watch
// ---------------------------------------------------------------------------------------------

function IssuesAndPrWatchTab({ projectId }: { readonly projectId: string }) {
  const [source, setSource] = useState("auto");
  const [search, setSearch] = useState("");
  const [providerId, setProviderId] = useState("claude_code");
  const [spawnNotice, setSpawnNotice] = useState<string | undefined>(undefined);
  const [watchSessionId, setWatchSessionId] = useState("");
  const [watchEnabled, setWatchEnabled] = useState(true);

  const effectiveSource = source === "auto" ? "" : source;
  const issuesQuery = useProjectIssues(projectId, effectiveSource, search, 25);
  const startFromIssue = useStartSessionFromIssue();
  const setPrWatch = useSetSessionPrWatch();

  const handleSpawnIssue = async (issue: ExternalIssue) => {
    const res = await startFromIssue
      .mutateAsync({
        projectId,
        issue,
        providerId,
        createWorktree: true,
      })
      .catch(() => undefined);
    if (res !== undefined) {
      setSpawnNotice(`Spawned session ${res.sessionId} on ${res.branchName}`);
      setWatchSessionId(res.sessionId);
    }
  };

  return (
    <div className="flex flex-col gap-6">
      <SettingsCard className="flex flex-col gap-3 p-4">
        <div className="flex flex-wrap items-center gap-2">
          <Select value={source} onValueChange={setSource}>
            <SelectTrigger className="h-7 w-[150px]">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              <SelectItem value="auto">Auto Forge</SelectItem>
              <SelectItem value="github">GitHub (`gh`)</SelectItem>
              <SelectItem value="gitlab">GitLab (`glab`)</SelectItem>
              <SelectItem value="linear">Linear GraphQL</SelectItem>
            </SelectContent>
          </Select>
          <Input
            className="max-w-[260px]"
            value={search}
            onChange={(e) => setSearch(e.target.value)}
            placeholder="Search issues…"
          />
          <Select value={providerId} onValueChange={setProviderId}>
            <SelectTrigger className="h-7 w-[160px]">
              <SelectValue />
            </SelectTrigger>
            <SelectContent>
              {KNOWN_PROVIDERS.map((pid) => (
                <SelectItem key={pid} value={pid}>
                  {pid}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </div>
        {spawnNotice !== undefined ? <p className="text-xs text-ok">{spawnNotice}</p> : null}
        {startFromIssue.isError ? (
          <p className="text-xs text-err">{describeConnectError(startFromIssue.error)}</p>
        ) : null}
      </SettingsCard>

      <SettingsCard>
        <SettingsTableHead className="grid-cols-[100px_minmax(0,1.6fr)_minmax(0,1.2fr)_180px]">
          <span>Issue</span>
          <span>Title & Labels</span>
          <span>Worktree Branch Preview</span>
          <span>Action</span>
        </SettingsTableHead>
        {(issuesQuery.data?.issues ?? []).map((issue) => {
          const previewBranch = deriveIssueWorktreeBranch(issue.externalId, issue.title);
          return (
            <SettingsTableRow
              key={`${issue.source}-${issue.externalId}`}
              className="grid-cols-[100px_minmax(0,1.6fr)_minmax(0,1.2fr)_180px]"
            >
              <span className="font-mono text-xs text-tx2">
                {issue.source}:{issue.externalId}
              </span>
              <div className="flex min-w-0 flex-col">
                <span className="truncate font-medium text-foreground">{issue.title}</span>
                <span className="truncate text-[11px] text-tx3">
                  {issue.state}
                  {issue.labels.length > 0 ? ` · ${issue.labels.join(", ")}` : ""}
                </span>
              </div>
              <span className="flex items-center gap-1 truncate font-mono text-xs text-tx3">
                <GitBranch className="size-3.5 shrink-0" />
                {previewBranch}
              </span>
              <div className="flex items-center gap-1.5">
                <Button
                  type="button"
                  size="xs"
                  variant="primary"
                  disabled={projectId.length === 0 || startFromIssue.isPending}
                  onClick={() => void handleSpawnIssue(issue)}
                >
                  {m.spec05_issues_spawn_worktree()}
                </Button>
                {issue.url.length > 0 ? (
                  <a
                    href={issue.url}
                    target="_blank"
                    rel="noreferrer"
                    className="inline-flex size-5 items-center justify-center text-tx3 hover:text-foreground"
                  >
                    <ExternalLink className="size-3.5" />
                  </a>
                ) : null}
              </div>
            </SettingsTableRow>
          );
        })}
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader
          title={m.spec05_issues_pr_watch_title()}
          description="Polls forge PR CI checks on an adaptive backoff and wakes the session on CI failure."
        />
        <SettingsRow label="Session PR Watch">
          <div className="flex flex-wrap items-center gap-2">
            <Input
              className="max-w-[260px]"
              value={watchSessionId}
              onChange={(e) => setWatchSessionId(e.target.value)}
              placeholder="Session ID"
            />
            <Switch checked={watchEnabled} onCheckedChange={setWatchEnabled} />
            <Button
              type="button"
              size="sm"
              variant="secondary"
              disabled={watchSessionId.trim().length === 0 || setPrWatch.isPending}
              onClick={() =>
                void setPrWatch
                  .mutateAsync({
                    sessionId: watchSessionId.trim(),
                    enabled: watchEnabled,
                    pollIntervalSeconds: 60,
                  })
                  .catch(() => undefined)
              }
            >
              Apply Watch
            </Button>
            {setPrWatch.data !== undefined ? (
              <StatusPill tone={setPrWatch.data.enabled ? "ok" : "idle"}>
                {setPrWatch.data.enabled ? "Watching PR CI" : "Paused"}
              </StatusPill>
            ) : null}
          </div>
        </SettingsRow>
      </SettingsCard>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Tab 3: Shared TaskSpec Markdown + DAG Tickets & Cross-Provider Review
// ---------------------------------------------------------------------------------------------

function SharedSpecsTab({ projectId }: { readonly projectId: string }) {
  const specsQuery = useTaskSpecs(projectId);
  const upsertSpec = useUpsertTaskSpec();
  const executeSpec = useExecuteTaskSpec();

  const [editingSpecId, setEditingSpecId] = useState("");
  const [title, setTitle] = useState("Multi-Agent Feature Specification");
  const [specMarkdown, setSpecMarkdown] = useState(
    "## Problem\nDescribe architectural invariants and acceptance checks.\n",
  );
  const [tickets, setTickets] = useState<readonly DraftTicketRow[]>([
    {
      ticketId: "t1-core",
      title: "Domain & Storage Layer",
      description: "Implement pure core types and SQLite persistence.",
      dependsOnCsv: "",
      assignedProviderId: "claude_code",
      assignedModelId: "",
      reviewerProviderId: "codex",
      state: TaskTicketState.PENDING,
    },
    {
      ticketId: "t2-rpc",
      title: "Daemon RPC & Verification",
      description: "Wire ConnectRPC handlers and cross-agent integration tests.",
      dependsOnCsv: "t1-core",
      assignedProviderId: "codex",
      assignedModelId: "",
      reviewerProviderId: "claude_code",
      state: TaskTicketState.PENDING,
    },
  ]);

  const dagInputs: DagTicketInput[] = tickets.map((t) => ({
    ticketId: t.ticketId,
    dependsOnTicketIds: t.dependsOnCsv
      .split(",")
      .map((s) => s.trim())
      .filter(Boolean),
    state: t.state,
  }));
  const dagAnalysis: TicketDagAnalysis = analyzeTicketDag(dagInputs);

  const updateTicket = (index: number, patch: Partial<DraftTicketRow>) => {
    setTickets((prev) =>
      prev.map((row, idx) => {
        if (idx !== index) {
          return row;
        }
        const merged = { ...row, ...patch };
        if (patch.assignedProviderId !== undefined && patch.reviewerProviderId === undefined) {
          merged.reviewerProviderId = suggestCrossProviderReviewer(
            patch.assignedProviderId,
            KNOWN_PROVIDERS,
          );
        }
        return merged;
      }),
    );
  };

  const addTicket = () => {
    const nextNum = tickets.length + 1;
    const prevId = tickets[tickets.length - 1]?.ticketId ?? "";
    setTickets((prev) => [
      ...prev,
      {
        ticketId: `t${nextNum}-step`,
        title: `Step ${nextNum}`,
        description: "",
        dependsOnCsv: prevId,
        assignedProviderId: "claude_code",
        assignedModelId: "",
        reviewerProviderId: suggestCrossProviderReviewer("claude_code", KNOWN_PROVIDERS),
        state: TaskTicketState.PENDING,
      },
    ]);
  };

  const loadExistingSpec = (spec: TaskSpec) => {
    setEditingSpecId(spec.specId);
    setTitle(spec.title);
    setSpecMarkdown(spec.specMarkdown);
    setTickets(
      spec.tickets.map((t) => ({
        ticketId: t.ticketId,
        title: t.title,
        description: t.description,
        dependsOnCsv: t.dependsOnTicketIds.join(", "),
        assignedProviderId: t.assignedProviderId || "claude_code",
        assignedModelId: t.assignedModelId,
        reviewerProviderId:
          t.reviewerProviderId ||
          suggestCrossProviderReviewer(t.assignedProviderId || "claude_code", KNOWN_PROVIDERS),
        state: t.state,
      })),
    );
  };

  const handleSaveSpec = async () => {
    if (!dagAnalysis.valid || title.trim().length === 0) {
      return;
    }
    const spec = create(TaskSpecSchema, {
      specId: editingSpecId,
      projectId,
      title: title.trim(),
      specMarkdown,
      status: "approved",
      tickets: tickets.map((t) =>
        create(TaskTicketSchema, {
          ticketId: t.ticketId.trim(),
          title: t.title.trim(),
          description: t.description.trim(),
          dependsOnTicketIds: t.dependsOnCsv
            .split(",")
            .map((s) => s.trim())
            .filter(Boolean),
          assignedProviderId: t.assignedProviderId,
          assignedModelId: t.assignedModelId.trim(),
          reviewerProviderId: t.reviewerProviderId,
          state: t.state,
        }),
      ),
    });
    const saved = await upsertSpec.mutateAsync({ spec }).catch(() => undefined);
    if (saved !== undefined) {
      setEditingSpecId(saved.specId);
    }
  };

  return (
    <div className="flex flex-col gap-6">
      <SettingsCard>
        <SettingsCardHeader
          title="Author Shared TaskSpec & Cross-Review DAG"
          action={
            <div className="flex items-center gap-2">
              <Button type="button" size="sm" variant="secondary" onClick={addTicket}>
                + Add Ticket
              </Button>
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={!dagAnalysis.valid || upsertSpec.isPending || title.trim().length === 0}
                onClick={() => void handleSaveSpec()}
              >
                <CodeSquare />
                {m.spec05_specs_save()}
              </Button>
            </div>
          }
        />
        <div>
          <SettingsRow label="Spec Title">
            <Input value={title} onChange={(e) => setTitle(e.target.value)} />
          </SettingsRow>
          <SettingsRow label="Specification (MD)">
            <Textarea
              rows={5}
              value={specMarkdown}
              onChange={(e) => setSpecMarkdown(e.target.value)}
            />
          </SettingsRow>
          <SettingsRow label="DAG Validation">
            {dagAnalysis.valid ? (
              <StatusPill tone="ok">
                Topological order: {dagAnalysis.topologicalOrder.join(" → ")}
              </StatusPill>
            ) : (
              <StatusPill tone="err">{dagAnalysis.error}</StatusPill>
            )}
          </SettingsRow>
        </div>

        <div className="flex flex-col gap-3 border-t border-background p-4">
          {tickets.map((ticket, index) => {
            const readiness = dagAnalysis.readinessById[ticket.ticketId.trim()];
            return (
              <div key={index} className="flex flex-col gap-2 bg-s2 p-3">
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-4">
                  <Input
                    value={ticket.ticketId}
                    onChange={(e) => updateTicket(index, { ticketId: e.target.value })}
                    placeholder="ticket-id"
                  />
                  <Input
                    value={ticket.title}
                    onChange={(e) => updateTicket(index, { title: e.target.value })}
                    placeholder="Ticket title"
                  />
                  <Input
                    value={ticket.dependsOnCsv}
                    onChange={(e) => updateTicket(index, { dependsOnCsv: e.target.value })}
                    placeholder="Depends on (comma IDs)"
                  />
                  <div className="flex items-center justify-between gap-2">
                    <StatusPill tone={readinessTone(readiness)}>
                      {readiness ?? "pending"}
                    </StatusPill>
                    <Button
                      type="button"
                      size="icon-xs"
                      variant="ghost"
                      disabled={tickets.length <= 1}
                      onClick={() => setTickets((prev) => prev.filter((_, idx) => idx !== index))}
                    >
                      <Trash />
                    </Button>
                  </div>
                </div>
                <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
                  <Select
                    value={ticket.assignedProviderId}
                    onValueChange={(val) => updateTicket(index, { assignedProviderId: val })}
                  >
                    <SelectTrigger className="h-7">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {KNOWN_PROVIDERS.map((pid) => (
                        <SelectItem key={pid} value={pid}>
                          Worker: {pid}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <Select
                    value={ticket.reviewerProviderId}
                    onValueChange={(val) => updateTicket(index, { reviewerProviderId: val })}
                  >
                    <SelectTrigger className="h-7">
                      <SelectValue />
                    </SelectTrigger>
                    <SelectContent>
                      {KNOWN_PROVIDERS.map((pid) => (
                        <SelectItem key={pid} value={pid}>
                          Reviewer: {pid}
                        </SelectItem>
                      ))}
                    </SelectContent>
                  </Select>
                  <Input
                    value={ticket.description}
                    onChange={(e) => updateTicket(index, { description: e.target.value })}
                    placeholder="Acceptance scope"
                  />
                </div>
              </div>
            );
          })}
        </div>
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader title={m.spec05_tab_specs()} />
        <SettingsTableHead className="grid-cols-[minmax(0,1.5fr)_90px_110px_180px]">
          <span>Spec</span>
          <span>Tickets</span>
          <span>Status</span>
          <span>Actions</span>
        </SettingsTableHead>
        {(specsQuery.data?.specs ?? []).map((spec) => (
          <SettingsTableRow
            key={spec.specId}
            className="grid-cols-[minmax(0,1.5fr)_90px_110px_180px]"
          >
            <div className="flex min-w-0 flex-col">
              <span className="truncate font-medium text-foreground">{spec.title}</span>
              <span className="font-mono text-[11px] text-tx3">
                v{spec.version} · {spec.specId.slice(-10)}
              </span>
            </div>
            <span className="font-mono text-xs text-tx2">{spec.tickets.length}</span>
            <StatusPill
              tone={
                spec.status === "completed"
                  ? "ok"
                  : spec.status === "failed"
                    ? "err"
                    : spec.status === "executing"
                      ? "info"
                      : "idle"
              }
            >
              {spec.status}
            </StatusPill>
            <div className="flex items-center gap-1.5">
              <Button
                type="button"
                size="xs"
                variant="secondary"
                onClick={() => loadExistingSpec(spec)}
              >
                Edit
              </Button>
              <Button
                type="button"
                size="xs"
                variant="primary"
                disabled={executeSpec.isPending}
                onClick={() =>
                  void executeSpec.mutateAsync({ specId: spec.specId }).catch(() => undefined)
                }
              >
                {m.spec05_specs_execute()}
              </Button>
            </div>
          </SettingsTableRow>
        ))}
      </SettingsCard>
    </div>
  );
}

// ---------------------------------------------------------------------------------------------
// Tab 4: Parallel N-Worktree Race Mode (2..=5 Contenders + Leaderboard + Pick Winner)
// ---------------------------------------------------------------------------------------------

function RaceModeTab({ projectId }: { readonly projectId: string }) {
  const racesQuery = useRaceGroups(projectId);
  const startRace = useStartRace();
  const selectWinner = useSelectRaceWinner();

  const [prompt, setPrompt] = useState(
    "Implement the requested optimization with full unit test coverage and minimal diff churn.",
  );
  const [baseBranch, setBaseBranch] = useState("main");
  const [verificationActionId, setVerificationActionId] = useState("test");
  const [pruneLosers, setPruneLosers] = useState(true);
  const [contenders, setContenders] = useState<readonly DraftContenderRow[]>([
    { providerId: "claude_code", modelId: "", reasoningEffort: "high" },
    { providerId: "codex", modelId: "", reasoningEffort: "high" },
  ]);

  const addContender = () => {
    if (contenders.length >= 5) {
      return;
    }
    const nextProvider = KNOWN_PROVIDERS[contenders.length % KNOWN_PROVIDERS.length] ?? "codex";
    setContenders((prev) => [
      ...prev,
      { providerId: nextProvider, modelId: "", reasoningEffort: "medium" },
    ]);
  };

  const handleStartRace = async () => {
    if (
      projectId.length === 0 ||
      prompt.trim().length === 0 ||
      contenders.length < 2 ||
      contenders.length > 5
    ) {
      return;
    }
    await startRace
      .mutateAsync({
        projectId,
        prompt: prompt.trim(),
        baseBranch: baseBranch.trim(),
        verificationActionId: verificationActionId.trim(),
        contenders: contenders.map((c) =>
          create(RaceContenderSpecSchema, {
            providerId: c.providerId,
            modelId: c.modelId.trim(),
            reasoningEffort: c.reasoningEffort,
          }),
        ),
      })
      .catch(() => undefined);
  };

  return (
    <div className="flex flex-col gap-6">
      <SettingsCard>
        <SettingsCardHeader
          title="Launch Parallel Branch Race (2–5 Contenders)"
          action={
            <div className="flex items-center gap-2">
              <Button
                type="button"
                size="sm"
                variant="secondary"
                disabled={contenders.length >= 5}
                onClick={addContender}
              >
                + Contender ({contenders.length}/5)
              </Button>
              <Button
                type="button"
                size="sm"
                variant="primary"
                disabled={
                  projectId.length === 0 ||
                  prompt.trim().length === 0 ||
                  contenders.length < 2 ||
                  startRace.isPending
                }
                onClick={() => void handleStartRace()}
              >
                {m.spec05_race_start()}
              </Button>
            </div>
          }
        />
        <div>
          <SettingsRow label="Shared Race Prompt">
            <Textarea rows={3} value={prompt} onChange={(e) => setPrompt(e.target.value)} />
          </SettingsRow>
          <SettingsRow label="Base & Verification">
            <div className="grid grid-cols-1 gap-2 sm:grid-cols-3">
              <Input
                value={baseBranch}
                onChange={(e) => setBaseBranch(e.target.value)}
                placeholder="Base branch (e.g. main)"
              />
              <Input
                value={verificationActionId}
                onChange={(e) => setVerificationActionId(e.target.value)}
                placeholder="Verification action (e.g. test)"
              />
              <label className="flex items-center gap-2 text-xs text-tx2">
                <Switch checked={pruneLosers} onCheckedChange={setPruneLosers} />
                Prune loser worktrees
              </label>
            </div>
          </SettingsRow>
        </div>
        <div className="flex flex-col gap-2 border-t border-background p-4">
          {contenders.map((row, idx) => (
            <div key={idx} className="grid grid-cols-1 gap-2 sm:grid-cols-4">
              <Select
                value={row.providerId}
                onValueChange={(val) =>
                  setContenders((prev) =>
                    prev.map((item, i) => (i === idx ? { ...item, providerId: val } : item)),
                  )
                }
              >
                <SelectTrigger className="h-7">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {KNOWN_PROVIDERS.map((pid) => (
                    <SelectItem key={pid} value={pid}>
                      #{idx + 1}: {pid}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <Input
                value={row.modelId}
                onChange={(e) =>
                  setContenders((prev) =>
                    prev.map((item, i) =>
                      i === idx ? { ...item, modelId: e.target.value } : item,
                    ),
                  )
                }
                placeholder="Model override (optional)"
              />
              <Select
                value={row.reasoningEffort}
                onValueChange={(val) =>
                  setContenders((prev) =>
                    prev.map((item, i) => (i === idx ? { ...item, reasoningEffort: val } : item)),
                  )
                }
              >
                <SelectTrigger className="h-7">
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  <SelectItem value="low">Low effort</SelectItem>
                  <SelectItem value="medium">Medium effort</SelectItem>
                  <SelectItem value="high">High effort</SelectItem>
                </SelectContent>
              </Select>
              <Button
                type="button"
                size="xs"
                variant="ghost"
                disabled={contenders.length <= 2}
                onClick={() => setContenders((prev) => prev.filter((_, i) => i !== idx))}
              >
                Remove
              </Button>
            </div>
          ))}
        </div>
        {startRace.isError ? (
          <p className="px-4 py-2 text-xs text-err">{describeConnectError(startRace.error)}</p>
        ) : null}
      </SettingsCard>

      {(racesQuery.data?.races ?? []).map((race) => {
        const ranked: RankedRaceContender[] = rankRaceContenders(race.contenders);
        return (
          <SettingsCard key={race.raceId}>
            <SettingsCardHeader
              title={race.prompt}
              description={`Base: ${race.baseBranch || "HEAD"} · Status: ${race.status}`}
            />
            <SettingsTableHead className="grid-cols-[52px_minmax(0,1.3fr)_90px_120px_90px_80px_120px]">
              <span>Rank</span>
              <span>Contender & Branch</span>
              <span>Duration</span>
              <span>Diff Stats</span>
              <span>Verify</span>
              <span>Cost</span>
              <span>Winner</span>
            </SettingsTableHead>
            {ranked.map(({ rank, contender }) => {
              const isWinner = race.winnerSessionId === contender.sessionId;
              return (
                <SettingsTableRow
                  key={contender.sessionId}
                  className="grid-cols-[52px_minmax(0,1.3fr)_90px_120px_90px_80px_120px]"
                >
                  <span className="font-mono text-xs font-semibold text-foreground">#{rank}</span>
                  <div className="flex min-w-0 flex-col">
                    <span className="truncate font-medium text-foreground">
                      {contender.providerId}
                      {contender.modelId ? ` · ${contender.modelId}` : ""}
                    </span>
                    <span className="truncate font-mono text-[11px] text-tx3">
                      {contender.branchName}
                    </span>
                  </div>
                  <span className="font-mono text-xs text-tx2">
                    {formatDurationMs(contender.durationMs)}
                  </span>
                  <span className="font-mono text-xs">
                    <span className="text-ok">+{contender.insertions}</span>{" "}
                    <span className="text-err">-{contender.deletions}</span>{" "}
                    <span className="text-tx3">({contender.filesChanged}f)</span>
                  </span>
                  <span>
                    {contender.verificationExitCode === undefined ? (
                      <StatusPill tone="idle">pending</StatusPill>
                    ) : contender.verificationExitCode === 0 ? (
                      <StatusPill tone="ok">exit 0</StatusPill>
                    ) : (
                      <StatusPill tone="err">exit {contender.verificationExitCode}</StatusPill>
                    )}
                  </span>
                  <span className="font-mono text-xs text-tx2">
                    ${contender.estimatedApiUsd.toFixed(2)}
                  </span>
                  <div>
                    {isWinner ? (
                      <StatusPill tone="ok">Winner</StatusPill>
                    ) : (
                      <Button
                        type="button"
                        size="xs"
                        variant="primary"
                        disabled={race.status === "winner_selected" || selectWinner.isPending}
                        onClick={() =>
                          void selectWinner
                            .mutateAsync({
                              raceId: race.raceId,
                              winnerSessionId: contender.sessionId,
                              pruneLosers,
                            })
                            .catch(() => undefined)
                        }
                      >
                        {m.spec05_race_pick_winner()}
                      </Button>
                    )}
                  </div>
                </SettingsTableRow>
              );
            })}
          </SettingsCard>
        );
      })}
    </div>
  );
}
