// SPDX-License-Identifier: AGPL-3.0-or-later

import { useRouterState } from "@tanstack/react-router";

const SETTINGS_PAGE_META: Record<string, { title: string; description: string }> = {
  "/settings": {
    title: "General",
    description: "Cluster overview, daemon health, and runtime availability.",
  },
  "/settings/accounts/new": {
    title: "New account profile",
    description: "Create a provider-isolated profile for sessions and quota tracking.",
  },
  "/settings/accounts": {
    title: "Accounts",
    description: "Provider accounts and credentials isolated per profile.",
  },
  "/settings/agents": {
    title: "Agents",
    description: "ACP entrypoints and PTY fallbacks detected on this machine.",
  },
  "/settings/peers": {
    title: "Peers",
    description: "Federated daemons and the active cluster connection.",
  },
  "/settings/worktrees": {
    title: "Worktrees",
    description: "Disk footprint, dirty state, and orphaned worktrees.",
  },
};

export function settingsPageMeta(pathname: string): { title: string; description: string } {
  return (
    SETTINGS_PAGE_META[pathname] ?? {
      title: "Settings",
      description: "Cluster, accounts, agents, and worktree configuration.",
    }
  );
}

export function SettingsPageHeader() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const meta = settingsPageMeta(pathname);
  return (
    <header className="mb-5">
      <h2 className="text-lg font-medium tracking-tight text-foreground">{meta.title}</h2>
      <p className="mt-1 text-sm text-muted-foreground">{meta.description}</p>
    </header>
  );
}
