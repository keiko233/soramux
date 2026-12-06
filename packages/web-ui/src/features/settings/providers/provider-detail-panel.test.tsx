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
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { ProviderDetailPanel } from "./provider-detail-panel";

const mutate = vi.fn();

vi.mock("../../../api/accounts", () => ({
  useUpdateAccountProfile: () => ({ mutate, isPending: false, isError: false, isSuccess: false }),
  useDeleteAccountProfile: () => ({ mutate, isPending: false, isError: false }),
  useCheckAccountStatus: () => ({ mutate, isPending: false, isError: false }),
  useProviderIntegration: () => ({
    data: undefined,
    isPending: false,
    isError: false,
    error: undefined,
    refetch: vi.fn(),
  }),
  useApplyProviderIntegration: () => ({
    mutate: mutate,
    isPending: false,
    isError: false,
    error: undefined,
  }),
}));

vi.mock("../../../api/cluster", () => ({
  useProfileCapabilities: () => ({ data: undefined, isError: false, error: undefined }),
  useAgentCapabilities: () => ({ data: { agents: [] }, isError: false, error: undefined }),
  useInstallAgentAdapter: () => ({ mutate, isPending: false, isError: false }),
}));

vi.mock("../../../api/sessions", () => ({
  useCreateSession: () => ({ mutate, isPending: false }),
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

function renderPanel(profile = authenticatedProfile()) {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  return render(
    <TransportProvider transport={transport}>
      <QueryClientProvider client={client}>
        <ProviderDetailPanel profile={profile} onDeleted={() => undefined} />
      </QueryClientProvider>
    </TransportProvider>,
  );
}

function authenticatedProfile() {
  return create(AccountProfileSchema, {
    profileId: "p-1",
    name: "Codex Work",
    provider: AgentProvider.CODEX,
    providerId: "codex",
    enabled: true,
    authReady: true,
    shortBadge: "CW",
    providerHomeDir: "~/.codex",
    isolatedConfigDir: "/tmp/profiles/codex-work",
    executablePath: "/usr/local/bin/codex",
    launchArgs: ["--profile", "work"],
    extraEnv: { OPENAI_API_KEY: "sk-secret", PLAIN: "value" },
    status: create(AccountStatusSchema, {
      profileId: "p-1",
      authState: AccountAuthState.AUTHENTICATED,
      identityLabel: "user@example.com",
      subscriptionTier: "ChatGPT Plus Subscription",
      binaryVersion: "v0.173.0",
      lastCheckedUnixMs: 1_700_000_000_000n,
    }),
  });
}

beforeEach(() => {
  mutate.mockReset();
});

afterEach(() => {
  cleanup();
});

describe("ProviderDetailPanel", () => {
  it("renders the signed-in identity, version, and runtime fields", () => {
    renderPanel();
    expect(screen.getByText("Codex Work")).toBeTruthy();
    expect(screen.getByText("v0.173.0", { exact: false })).toBeTruthy();
    expect(screen.getByText("user@example.com", { exact: false })).toBeTruthy();
    expect(screen.getByText("ChatGPT Plus Subscription", { exact: false })).toBeTruthy();
    expect((screen.getByLabelText("CODEX_HOME path") as HTMLInputElement).value).toBe("~/.codex");
  });

  it("saves edited form values through UpdateAccountProfile", async () => {
    renderPanel();
    const nameInput = screen.getByLabelText("Display name", {
      selector: "input",
    }) as HTMLInputElement;
    fireEvent.change(nameInput, { target: { value: "Codex Personal" } });

    const save = screen.getByRole("button", { name: "Save" });
    await waitFor(() => expect((save as HTMLButtonElement).disabled).toBe(false));
    fireEvent.click(save);

    expect(mutate).toHaveBeenCalledTimes(1);
    const [request] = mutate.mock.calls[0] as [{ name?: string; replaceLaunchArgs: boolean }];
    expect(request.name).toBe("Codex Personal");
    expect(request.replaceLaunchArgs).toBe(true);
  });

  it("masks sensitive extra environment values", () => {
    renderPanel();
    const envToggle = screen.getByRole("button", { name: /Advanced: extra environment/ });
    fireEvent.click(envToggle);
    const secret = screen.getByDisplayValue("sk-secret") as HTMLInputElement;
    expect(secret.type).toBe("password");
    const plain = screen.getByDisplayValue("value") as HTMLInputElement;
    expect(plain.type).toBe("text");
  });

  it("shows the unauthenticated state when no identity is probed", () => {
    renderPanel(
      create(AccountProfileSchema, {
        profileId: "p-2",
        name: "Claude",
        provider: AgentProvider.CLAUDE_CODE,
        providerId: "claude_code",
        enabled: true,
        authReady: false,
        status: create(AccountStatusSchema, {
          profileId: "p-2",
          authState: AccountAuthState.UNAUTHENTICATED,
          lastCheckedUnixMs: 1_700_000_000_000n,
        }),
      }),
    );
    expect(screen.getByText("Not signed in", { exact: false })).toBeTruthy();
  });

  it("shows a never-checked hint without a status snapshot", () => {
    renderPanel(
      create(AccountProfileSchema, {
        profileId: "p-3",
        name: "OpenCode",
        provider: AgentProvider.OPENCODE,
        providerId: "opencode",
        enabled: true,
        authReady: false,
      }),
    );
    expect(screen.getByText("Not checked yet")).toBeTruthy();
  });
});
