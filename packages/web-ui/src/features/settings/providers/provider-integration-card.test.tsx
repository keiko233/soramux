// @vitest-environment happy-dom
// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  IntegrationAction,
  IntegrationArtifactKind,
  IntegrationArtifactState,
  IntegrationArtifactStatusSchema,
  IntegrationScope,
  McpSurface,
  ProviderIntegrationStatusSchema,
  ToolIntegrationMode,
  type ApplyProviderIntegrationRequest,
  type UpdateAccountProfileRequest,
} from "@soramux/proto-ts";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { TransportProvider } from "@connectrpc/connect-query";
import type { Transport } from "@connectrpc/connect";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ProviderIntegrationCard } from "./provider-integration-card";

const applyMutate = vi.fn();
const updateMutate = vi.fn();
const status = vi.hoisted(() => ({ current: undefined as unknown }));

vi.mock("../../../api/accounts", () => ({
  useProviderIntegration: () => ({
    data: status.current,
    isPending: false,
    isError: false,
    error: undefined,
    refetch: vi.fn(),
  }),
  useApplyProviderIntegration: () => ({
    mutate: applyMutate,
    isPending: false,
    isError: false,
    error: undefined,
  }),
  useUpdateAccountProfile: () => ({
    mutate: updateMutate,
    isPending: false,
    isError: false,
    error: undefined,
  }),
}));

const transport = {
  async unary() {
    throw new Error("unexpected unary call");
  },
  async stream() {
    throw new Error("unexpected stream call");
  },
} as unknown as Transport;

function integrationStatus() {
  return create(ProviderIntegrationStatusSchema, {
    profileId: "p-1",
    providerId: "claude_code",
    configuredMode: ToolIntegrationMode.UNSPECIFIED,
    recommendedMode: ToolIntegrationMode.HYBRID,
    effectiveMode: ToolIntegrationMode.HYBRID,
    configuredMcpSurface: McpSurface.UNSPECIFIED,
    recommendedMcpSurface: McpSurface.CORE,
    effectiveMcpSurface: McpSurface.CORE,
    supportedModes: [
      ToolIntegrationMode.HYBRID,
      ToolIntegrationMode.MCP,
      ToolIntegrationMode.SKILL_CLI,
      ToolIntegrationMode.PROMPT_CLI,
      ToolIntegrationMode.DISABLED,
    ],
    recommendationReason:
      "Claude Code supports ACP MCP servers, profile skills and native system prompts",
    hostOverlap: false,
    profileArtifacts: [
      create(IntegrationArtifactStatusSchema, {
        kind: IntegrationArtifactKind.SKILL,
        name: "soramux-orchestration",
        path: "/tmp/profile/skills/soramux-orchestration",
        state: IntegrationArtifactState.INSTALLED,
        detail: "managed copy up to date",
      }),
      create(IntegrationArtifactStatusSchema, {
        kind: IntegrationArtifactKind.SKILL,
        name: "soramux-tasks",
        path: "/tmp/profile/skills/soramux-tasks",
        state: IntegrationArtifactState.UNMANAGED_CONFLICT,
        detail: "unmanaged directory",
      }),
      create(IntegrationArtifactStatusSchema, {
        kind: IntegrationArtifactKind.SKILL,
        name: "soramux-worktree",
        path: "/tmp/profile/skills/soramux-worktree",
        state: IntegrationArtifactState.SKIPPED_HOST_OVERLAP,
        detail: "refusing to write skills",
      }),
      create(IntegrationArtifactStatusSchema, {
        kind: IntegrationArtifactKind.CLI_SHIM,
        name: "soramux",
        path: "/tmp/data/bin/soramux",
        state: IntegrationArtifactState.INSTALLED,
      }),
    ],
    hostArtifacts: [],
    warnings: ["Codex shell sandbox may block Unix socket connect()"],
    plannedActions: [],
  });
}

function renderCard() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <TransportProvider transport={transport}>
      <QueryClientProvider client={client}>
        <ProviderIntegrationCard profileId="p-1" />
      </QueryClientProvider>
    </TransportProvider>,
  );
}

beforeEach(() => {
  applyMutate.mockReset();
  updateMutate.mockReset();
  status.current = integrationStatus();
});

afterEach(() => {
  cleanup();
});

describe("ProviderIntegrationCard", () => {
  it("renders the recommendation, mode/surface, artifacts and warnings", () => {
    renderCard();
    expect(screen.getByText("Tool Integration")).toBeTruthy();
    expect(screen.getByText(/Claude Code supports ACP MCP servers/)).toBeTruthy();
    expect(screen.getByText("Effective: Hybrid (MCP + Skill)")).toBeTruthy();
    expect(screen.getByLabelText("Tool integration mode")).toBeTruthy();
    expect(screen.getByLabelText("MCP surface")).toBeTruthy();
    expect(screen.getByText("soramux-orchestration")).toBeTruthy();
    expect(screen.getByText("Unmanaged conflict")).toBeTruthy();
    expect(screen.getByText("Skipped (host overlap)")).toBeTruthy();
    expect(screen.getByText(/Codex shell sandbox/)).toBeTruthy();
  });

  it("only offers supported modes plus Auto in the mode selector", () => {
    status.current = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      supportedModes: [ToolIntegrationMode.DISABLED],
    });
    renderCard();
    const select = screen.getByLabelText("Tool integration mode") as HTMLSelectElement;
    expect([...select.options].map((option) => option.textContent)).toEqual([
      "Auto (Recommended)",
      "Disabled",
    ]);
  });

  it("hides the MCP surface selector when the effective mode does not use MCP", () => {
    status.current = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      effectiveMode: ToolIntegrationMode.PROMPT_CLI,
    });
    renderCard();
    expect(screen.queryByLabelText("MCP surface")).toBeNull();
  });

  it("applies an explicit mode through APPLY_MODE", () => {
    renderCard();
    fireEvent.change(screen.getByLabelText("Tool integration mode"), {
      target: { value: String(ToolIntegrationMode.MCP) },
    });
    expect(applyMutate).toHaveBeenCalledTimes(1);
    const [request] = applyMutate.mock.calls[0] as [ApplyProviderIntegrationRequest];
    expect(request.action).toBe(IntegrationAction.APPLY_MODE);
    expect(request.scope).toBe(IntegrationScope.PROFILE);
    expect(request.mode).toBe(ToolIntegrationMode.MCP);
    expect(request.mcpSurface).toBeUndefined();
  });

  it("resets to Auto through UpdateAccountProfile", () => {
    status.current = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      configuredMode: ToolIntegrationMode.MCP,
    });
    renderCard();
    fireEvent.change(screen.getByLabelText("Tool integration mode"), {
      target: { value: String(ToolIntegrationMode.UNSPECIFIED) },
    });
    expect(updateMutate).toHaveBeenCalledTimes(1);
    const [request] = updateMutate.mock.calls[0] as [UpdateAccountProfileRequest];
    expect(request.profileId).toBe("p-1");
    expect(request.toolIntegrationMode).toBe(ToolIntegrationMode.UNSPECIFIED);
  });

  it("changes the MCP surface with APPLY_MODE including the current mode", () => {
    renderCard();
    fireEvent.change(screen.getByLabelText("MCP surface"), {
      target: { value: String(McpSurface.DEFERRED) },
    });
    expect(applyMutate).toHaveBeenCalledTimes(1);
    const [request] = applyMutate.mock.calls[0] as [ApplyProviderIntegrationRequest];
    expect(request.action).toBe(IntegrationAction.APPLY_MODE);
    expect(request.mcpSurface).toBe(McpSurface.DEFERRED);
  });

  it("resets an explicit surface to auto without changing an already-auto mode", () => {
    status.current = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      configuredMcpSurface: McpSurface.DEFERRED,
    });
    renderCard();
    fireEvent.change(screen.getByLabelText("MCP surface"), {
      target: { value: String(McpSurface.UNSPECIFIED) },
    });
    expect(updateMutate).toHaveBeenCalledTimes(1);
    const [request] = updateMutate.mock.calls[0] as [UpdateAccountProfileRequest];
    expect(request.toolIntegrationMode).toBeUndefined();
    expect(request.mcpSurface).toBe(McpSurface.UNSPECIFIED);
  });

  it("previews and confirms a host-scope install", async () => {
    const preview = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      plannedActions: ["create soramux-orchestration: /home/me/.claude/skills"],
    });
    applyMutate.mockImplementation(
      (
        request: ApplyProviderIntegrationRequest,
        options?: { onSuccess?: (result: unknown) => void },
      ) => {
        if (request.scope === IntegrationScope.HOST && request.dryRun) {
          options?.onSuccess?.(preview);
        }
        if (request.scope === IntegrationScope.HOST && !request.dryRun) {
          options?.onSuccess?.(preview);
        }
      },
    );
    renderCard();
    fireEvent.click(screen.getByRole("button", { name: "Install Host Skills" }));

    const dryCall = applyMutate.mock.calls[0] as [ApplyProviderIntegrationRequest];
    expect(dryCall[0].scope).toBe(IntegrationScope.HOST);
    expect(dryCall[0].dryRun).toBe(true);

    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByText("Host skill install preview")).toBeTruthy();
    expect(within(dialog).getByText(/create soramux-orchestration/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Install to host" }));

    await waitFor(() => expect(applyMutate).toHaveBeenCalledTimes(2));
    const realCall = applyMutate.mock.calls[1] as [ApplyProviderIntegrationRequest];
    expect(realCall[0].scope).toBe(IntegrationScope.HOST);
    expect(realCall[0].dryRun).toBe(false);
  });

  it("cleans managed skills through UNINSTALL", () => {
    renderCard();
    fireEvent.click(screen.getByRole("button", { name: "Clean Managed Skills" }));
    expect(applyMutate).toHaveBeenCalledTimes(1);
    const [request] = applyMutate.mock.calls[0] as [ApplyProviderIntegrationRequest];
    expect(request.action).toBe(IntegrationAction.UNINSTALL);
    expect(request.scope).toBe(IntegrationScope.PROFILE);
  });

  it("shows the host-overlap notice and empty artifact state", () => {
    status.current = create(ProviderIntegrationStatusSchema, {
      ...integrationStatus(),
      hostOverlap: true,
      profileArtifacts: [],
      hostArtifacts: [],
    });
    renderCard();
    expect(screen.getByText(/overlaps a host provider home/)).toBeTruthy();
    expect(screen.getByText("No integration details reported.")).toBeTruthy();
  });
});
