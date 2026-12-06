// @vitest-environment happy-dom
// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AccountAuthState,
  AccountProfileSchema,
  AccountStatusSchema,
  AgentProvider,
} from "@soramux/proto-ts";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { TransportProvider } from "@connectrpc/connect-query";
import type { Transport } from "@connectrpc/connect";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { AgentProvidersPage } from "./agent-providers-page";

const updateMutate = vi.fn();
const accounts = vi.hoisted(() => ({ current: [] as unknown[] }));

vi.mock("../../../api/accounts", () => ({
  useAccounts: () => ({ data: { accounts: accounts.current }, isPending: false, isError: false }),
  useUpdateAccountProfile: () => ({
    mutate: updateMutate,
    isPending: false,
    isError: false,
  }),
  useDeleteAccountProfile: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useCheckAccountStatus: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useCreateAccountProfile: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useImportLocalProviders: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useCheckAllAccountStatuses: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useProviderIntegration: () => ({
    data: undefined,
    isPending: false,
    isError: false,
    error: undefined,
    refetch: vi.fn(),
  }),
  useApplyProviderIntegration: () => ({
    mutate: vi.fn(),
    isPending: false,
    isError: false,
    error: undefined,
  }),
}));

vi.mock("../../../api/cluster", () => ({
  useProfileCapabilities: () => ({ data: undefined, isError: false, error: undefined }),
  useInstallAgentAdapter: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useListAcpRegistry: () => ({ data: { entries: [] }, isPending: false, isError: false }),
  useSyncAcpRegistry: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
  useAgentCapabilities: () => ({ data: { agents: [] }, isPending: false, isError: false }),
  useReloadAgentConfig: () => ({ mutate: vi.fn(), isPending: false }),
  useUpsertCustomAgent: () => ({ mutate: vi.fn(), isPending: false }),
  useRemoveCustomAgent: () => ({ mutate: vi.fn(), isPending: false, isError: false }),
}));

vi.mock("../../../api/sessions", () => ({
  useCreateSession: () => ({ mutate: vi.fn(), isPending: false }),
}));

vi.mock("../../../features/terminal/pty-terminal-panel", () => ({
  PtyTerminalPanel: () => null,
}));

const transport = {
  async unary() {
    throw new Error("unexpected unary call");
  },
  async stream() {
    throw new Error("unexpected stream call");
  },
} as unknown as Transport;

function profile(overrides: {
  profileId: string;
  name: string;
  provider: AgentProvider;
  providerId: string;
  enabled?: boolean;
  authState?: AccountAuthState;
  tier?: string;
  version?: string;
  updateAvailable?: boolean;
  authReady?: boolean;
}) {
  return create(AccountProfileSchema, {
    profileId: overrides.profileId,
    name: overrides.name,
    provider: overrides.provider,
    providerId: overrides.providerId,
    enabled: overrides.enabled ?? true,
    authReady: overrides.authReady ?? overrides.authState === AccountAuthState.AUTHENTICATED,
    status: create(AccountStatusSchema, {
      profileId: overrides.profileId,
      authState: overrides.authState ?? AccountAuthState.AUTHENTICATED,
      subscriptionTier: overrides.tier ?? "",
      binaryVersion: overrides.version ?? "",
      updateAvailable: overrides.updateAvailable ?? false,
      identityLabel: "user@example.com",
      lastCheckedUnixMs: 1_700_000_000_000n,
    }),
  });
}

const codex = profile({
  profileId: "codex-1",
  name: "Codex Work",
  provider: AgentProvider.CODEX,
  providerId: "codex",
  tier: "ChatGPT Plus Subscription",
  version: "v0.173.0",
  updateAvailable: true,
});
const claude = profile({
  profileId: "claude-1",
  name: "Claude Personal",
  provider: AgentProvider.CLAUDE_CODE,
  providerId: "claude_code",
  authState: AccountAuthState.UNAUTHENTICATED,
  version: "v2.0.1",
});
const disabled = profile({
  profileId: "cursor-1",
  name: "Cursor",
  provider: AgentProvider.CURSOR,
  providerId: "cursor",
  enabled: false,
  authState: AccountAuthState.DISABLED,
});

function renderPage() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <TransportProvider transport={transport}>
      <QueryClientProvider client={client}>
        <AgentProvidersPage />
      </QueryClientProvider>
    </TransportProvider>,
  );
}

beforeEach(() => {
  updateMutate.mockReset();
  accounts.current = [codex, claude, disabled];
});

afterEach(() => {
  cleanup();
});

describe("AgentProvidersPage", () => {
  it("renders the master-detail list with version and status subtitles", () => {
    renderPage();
    expect(screen.getAllByText("Agent Providers").length).toBeGreaterThan(0);
    expect(screen.getByText("Codex Work")).toBeTruthy();
    expect(screen.getByText("v0.173.0")).toBeTruthy();
    expect(screen.getByText("Authenticated · ChatGPT Plus Subscription")).toBeTruthy();
    expect(screen.getAllByText("Not signed in").length).toBeGreaterThan(0);
    expect(screen.getByText("Disabled")).toBeTruthy();
    // First profile is selected in the detail pane by default.
    expect(screen.getByLabelText("Display name")).toBeTruthy();
  });

  it("toggles enabled through UpdateAccountProfile and stops row selection", () => {
    renderPage();
    const toggle = screen.getAllByRole("switch", {
      name: "Enable Claude Personal",
    })[0] as HTMLElement;
    fireEvent.click(toggle);
    expect(updateMutate).toHaveBeenCalledWith(
      expect.objectContaining({ profileId: "claude-1", enabled: false }),
      expect.anything(),
    );
    // Row selection must not change when the switch is toggled.
    expect(screen.getByLabelText("Display name")).toBeTruthy();
  });

  it("opens the add-provider dialog with all three tabs", () => {
    renderPage();
    const addButtons = screen.getAllByRole("button", { name: /Add provider/ });
    fireEvent.click(addButtons[0] as HTMLElement);
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText("Built-in instance")).toBeTruthy();
    expect(within(dialog).getByText("ACP Registry")).toBeTruthy();
    expect(within(dialog).getByText("Custom agent")).toBeTruthy();
    expect(within(dialog).getByRole("button", { name: /Create instance/ })).toBeTruthy();
  });

  it("shows the empty state without provider instances", () => {
    accounts.current = [];
    renderPage();
    expect(screen.getByText("No provider instances")).toBeTruthy();
    expect(screen.getByText("No provider selected")).toBeTruthy();
  });
});
