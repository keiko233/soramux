// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AccountFailoverPolicySchema,
  GetAccountFailoverPoliciesResponseSchema,
  ListProjectsResponseSchema,
  type GetAccountFailoverPoliciesResponse,
  type ListProjectsResponse,
  ProjectKind,
  ProjectSchema,
} from "@soramux/proto-ts";
import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";
import {
  accountFailoverPoliciesQueryOptions,
  patchCachedFailoverPolicy,
  patchCachedProject,
} from "../../api/multi-repo-and-failover";
import { projectsQueryOptions } from "../../api/workspace";
import {
  defaultHandoffBranchName,
  extractWorktreeSlugFromPath,
  parseSoramuxTomlActions,
  promoteFallbackProfile,
  resolveEffectiveFailoverPolicy,
} from "./project-actions-bar";

describe("parseSoramuxTomlActions", () => {
  it("extracts shell and argv actions while ignoring non-action sections and comments", () => {
    const toml = `
version = 1

[ports]
PORT = 3000

[hooks]
setup = ["pnpm install --prefer-offline"]

[actions.dev]
label = "Dev Server" # inline comment
command = ["pnpm", "dev", "--port", "\${SORAMUX_PORT_WEB}"]
cwd = "packages/web-ui"

[actions.test]
command = "cargo test --workspace"
`;
    const parsed = parseSoramuxTomlActions(toml);
    expect(parsed).toEqual([
      {
        actionId: "dev",
        label: "Dev Server",
        commandPreview: "pnpm dev --port ${SORAMUX_PORT_WEB}",
        cwd: "packages/web-ui",
      },
      {
        actionId: "test",
        label: "test",
        commandPreview: "cargo test --workspace",
        cwd: undefined,
      },
    ]);
  });

  it("skips incomplete action blocks without a command", () => {
    const parsed = parseSoramuxTomlActions(`
[actions.broken]
label = "Missing Command"
`);
    expect(parsed).toEqual([]);
  });
});

describe("worktree handoff helpers", () => {
  it("extracts worktree slugs from unix and windows paths", () => {
    expect(extractWorktreeSlugFromPath("/repo/.worktree/feat-hooks/packages/web")).toBe(
      "feat-hooks",
    );
    expect(extractWorktreeSlugFromPath("C:\\repo\\.worktree\\fix-429")).toBe("fix-429");
    expect(extractWorktreeSlugFromPath("/repo/.worktree/.shared-target")).toBeUndefined();
    expect(extractWorktreeSlugFromPath("/repo/main")).toBeUndefined();
  });

  it("derives sensible default handoff branch names", () => {
    expect(defaultHandoffBranchName("01937a8b-1234-7000-8000-abcdef123456", "main")).toBe(
      "smux/handoff-123456",
    );
    expect(defaultHandoffBranchName("sess-1", "feat-quota")).toBe("smux/feat-quota");
    expect(defaultHandoffBranchName("sess-1", "smux/already-prefixed")).toBe(
      "smux/already-prefixed",
    );
  });
});

describe("quota failover policy helpers & query cache patchers", () => {
  it("resolves provider-specific policy before global wildcard fallback", () => {
    const policies = [
      create(AccountFailoverPolicySchema, {
        providerId: "*",
        autoSwitchOnRateLimit: true,
        proactiveThresholdPercent: 98,
        autoResumeOnReset: true,
      }),
      create(AccountFailoverPolicySchema, {
        providerId: "claude_code",
        autoSwitchOnRateLimit: true,
        fallbackProfileIds: ["prof-work", "prof-team"],
        proactiveThresholdPercent: 90,
        autoResumeOnReset: false,
      }),
    ];

    const claude = resolveEffectiveFailoverPolicy(policies, "claude_code");
    expect(claude.fallbackProfileIds).toEqual(["prof-work", "prof-team"]);
    expect(claude.proactiveThresholdPercent).toBe(90);
    expect(claude.autoResumeOnReset).toBe(false);

    const codex = resolveEffectiveFailoverPolicy(policies, "codex");
    expect(codex.autoSwitchOnRateLimit).toBe(true);
    expect(codex.proactiveThresholdPercent).toBe(98);
    expect(codex.autoResumeOnReset).toBe(true);
  });

  it("promotes fallback profile order without duplicates", () => {
    expect(promoteFallbackProfile(["p1", "p2", "p3"], "p3")).toEqual(["p1", "p3", "p2"]);
    expect(promoteFallbackProfile(["p1", "p2"], "p1")).toEqual(["p1", "p2"]);
    expect(promoteFallbackProfile(["p1"], "p2")).toEqual(["p2", "p1"]);
  });

  it("patches ListProjects and GetAccountFailoverPolicies query caches", () => {
    const client = new QueryClient();
    const initialProject = create(ProjectSchema, {
      projectId: "proj-1",
      name: "Mono",
      kind: ProjectKind.SINGLE_REPO,
      configApprovalRequired: true,
    });
    client.setQueryData(
      projectsQueryOptions("local").queryKey,
      create(ListProjectsResponseSchema, { projects: [initialProject] }),
    );

    const approvedProject = create(ProjectSchema, {
      projectId: "proj-1",
      name: "Mono",
      kind: ProjectKind.WORKSPACE,
      configApprovalRequired: false,
    });
    patchCachedProject(client, approvedProject, "local");
    const cachedProjects = client.getQueryData<ListProjectsResponse>(
      projectsQueryOptions("local").queryKey,
    );
    expect(cachedProjects?.projects[0]?.configApprovalRequired).toBe(false);
    expect(cachedProjects?.projects[0]?.kind).toBe(ProjectKind.WORKSPACE);

    client.setQueryData(
      accountFailoverPoliciesQueryOptions("local").queryKey,
      create(GetAccountFailoverPoliciesResponseSchema, { policies: [] }),
    );
    const updatedPolicy = create(AccountFailoverPolicySchema, {
      providerId: "claude_code",
      autoSwitchOnRateLimit: true,
      fallbackProfileIds: ["prof-2"],
    });
    patchCachedFailoverPolicy(client, updatedPolicy, "local");
    const cachedPolicies = client.getQueryData<GetAccountFailoverPoliciesResponse>(
      accountFailoverPoliciesQueryOptions("local").queryKey,
    );
    expect(cachedPolicies?.policies).toHaveLength(1);
    expect(cachedPolicies?.policies[0]?.fallbackProfileIds).toEqual(["prof-2"]);
  });
});
