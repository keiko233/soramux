// SPDX-License-Identifier: AGPL-3.0-or-later

import { useRouterState } from "@tanstack/react-router";
import { m } from "../../../../paraglide/messages.js";

const SETTINGS_PAGE_META: Record<string, () => { title: string; description: string }> = {
  "/settings": () => ({
    title: m.settings_page_general_title(),
    description: m.settings_page_general_description(),
  }),
  "/settings/accounts/new": () => ({
    title: m.settings_providers_title(),
    description: m.settings_providers_add_description(),
  }),
  "/settings/accounts": () => ({
    title: m.settings_providers_title(),
    description: m.settings_providers_description(),
  }),
  "/settings/agents": () => ({
    title: m.settings_providers_title(),
    description: m.settings_providers_description(),
  }),
  "/settings/peers": () => ({
    title: m.settings_page_peers_title(),
    description: m.settings_page_peers_description(),
  }),
  "/settings/worktrees": () => ({
    title: m.settings_page_worktrees_title(),
    description: m.settings_page_worktrees_description(),
  }),
  "/settings/automations": () => ({
    title: m.spec05_page_title(),
    description: m.spec05_page_description(),
  }),
};

function settingsPageMeta(pathname: string): { title: string; description: string } {
  const meta = SETTINGS_PAGE_META[pathname];
  return meta === undefined
    ? {
        title: m.settings_fallback_title(),
        description: m.settings_fallback_description(),
      }
    : meta();
}

export function SettingsPageHeader() {
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  // The providers page renders its own T3-Code-style master-detail toolbar.
  if (
    pathname === "/settings/accounts" ||
    pathname === "/settings/accounts/" ||
    pathname === "/settings/accounts/new" ||
    pathname === "/settings/agents"
  ) {
    return null;
  }
  const meta = settingsPageMeta(pathname);
  return (
    <header className="mb-6 flex flex-col gap-1">
      <h1 className="text-[20px] leading-7 font-semibold tracking-tight text-foreground">
        {meta.title}
      </h1>
      <p className="text-[13px] leading-5 text-tx3">{meta.description}</p>
    </header>
  );
}
