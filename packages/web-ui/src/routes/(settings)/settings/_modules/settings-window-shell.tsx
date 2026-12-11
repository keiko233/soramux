// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet, useRouterState } from "@tanstack/react-router";
import type { ComponentType } from "react";
import Boxes from "~icons/solar/layers-linear";
import Command from "~icons/solar/command-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import Server from "~icons/solar/server-square-linear";
import Bot from "~icons/solar/bot-linear";
import { useClusterInfo } from "../../../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { cn } from "../../../../components/ui/cn";
import { m } from "../../../../paraglide/messages.js";
import { WindowHostProvider, useWindowHost } from "../../../../platform/window-host-provider";
import type { SettingsPath } from "../../../../platform/window-spec";
import { SettingsPageHeader } from "./settings-page-header";

interface NavItem {
  readonly to: SettingsPath | "/settings/automations";
  readonly label: string;
  readonly icon: ComponentType<{ readonly className?: string }>;
  readonly exact?: boolean;
}

const NAV_ITEMS: readonly NavItem[] = [
  {
    to: "/settings",
    get label() {
      return m.settings_nav_general();
    },
    icon: Server,
    exact: true,
  },
  {
    to: "/settings/accounts",
    get label() {
      return m.settings_providers_nav();
    },
    icon: Bot,
  },
  {
    to: "/settings/peers",
    get label() {
      return m.settings_nav_peers();
    },
    icon: Boxes,
  },
  {
    to: "/settings/worktrees",
    get label() {
      return m.settings_nav_worktrees();
    },
    icon: GitBranch,
  },
  {
    to: "/settings/automations",
    get label() {
      return m.spec05_nav_automations();
    },
    icon: Command,
  },
];

const PROVIDER_PATHS = new Set([
  "/settings/accounts",
  "/settings/accounts/",
  "/settings/accounts/new",
  "/settings/agents",
]);

const PAGE_MAX_WIDTH: Record<string, string> = {
  "/settings/peers": "max-w-[800px]",
  "/settings/worktrees": "max-w-[860px]",
  "/settings/automations": "max-w-[960px]",
};

/**
 * Settings window layout. The provider must wrap the frame: `useWindowHost()`
 * is only valid below `WindowHostProvider`.
 */
export function SettingsWindowShell() {
  return (
    <WindowHostProvider currentWindow="settings">
      <SettingsWindowFrame />
    </WindowHostProvider>
  );
}

function SettingsWindowFrame() {
  const activeClusterId = useActiveClusterId();
  const cluster = useClusterInfo();
  const { isEmbedded } = useWindowHost();
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const providers = PROVIDER_PATHS.has(pathname);
  const clusterName =
    cluster.data?.self?.displayName ||
    (activeClusterId === LOCAL_CLUSTER_ID ? m.settings_cluster_badge_local() : activeClusterId);
  const clusterBadge =
    activeClusterId === LOCAL_CLUSTER_ID
      ? m.settings_cluster_badge_local()
      : m.settings_cluster_badge_remote();

  return (
    <div className="flex h-screen min-h-0 flex-col bg-background text-foreground">
      {/* Embedded in the main window's dialog, the dialog chrome provides the
          title bar and close button; only a standalone window draws its own. */}
      {isEmbedded ? null : (
        <header className="flex h-10 shrink-0 items-center gap-3 bg-side px-4">
          <span className="flex size-6 items-center justify-center bg-ac text-[11px] font-bold text-ac-ink">
            s
          </span>
          <h1 className="text-[13px] font-semibold tracking-tight">{m.settings_title()}</h1>
        </header>
      )}

      <div className="flex min-h-0 flex-1 flex-col md:flex-row md:overflow-hidden">
        <aside className="shrink-0 bg-side md:flex md:w-[232px] md:flex-col md:border-r md:border-background">
          <nav
            aria-label={m.settings_sections_aria()}
            className="flex gap-0.5 overflow-x-auto p-3 md:flex-col"
          >
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              return (
                <Link
                  key={item.to}
                  to={item.to}
                  activeOptions={item.exact ? { exact: true } : { exact: false }}
                  className="flex h-[34px] min-h-[34px] shrink-0 items-center gap-2 px-2 text-[13px] whitespace-nowrap text-tx2 transition-colors hover:bg-s2 hover:text-foreground"
                  activeProps={{
                    className: "bg-s3 text-foreground",
                  }}
                >
                  <Icon className="size-4 shrink-0" />
                  <span className="truncate">{item.label}</span>
                </Link>
              );
            })}
          </nav>
          <div className="hidden flex-1 md:block" />
          <div className="hidden flex-col gap-2 border-t border-background px-4 pt-3.5 pb-4 md:flex">
            <span className="inline-flex h-5 items-center gap-1.5 self-start bg-s3 px-1 text-[11px] leading-none font-medium text-tx2">
              <span className="size-1.5 shrink-0 bg-ok" aria-hidden="true" />
              {clusterBadge} · {clusterName}
            </span>
            <p className="text-[11px] leading-4 text-tx3">{m.settings_sidebar_note()}</p>
          </div>
        </aside>

        <main
          className={cn(
            "min-h-0 min-w-0 flex-1",
            providers ? "flex flex-col overflow-hidden" : "overflow-y-auto",
          )}
        >
          {providers ? (
            <Outlet />
          ) : (
            <div
              className={cn(
                "mx-auto flex w-full flex-col px-8 pt-7 pb-10",
                PAGE_MAX_WIDTH[pathname] ?? "max-w-[720px]",
              )}
            >
              <SettingsPageHeader />
              <Outlet />
            </div>
          )}
        </main>
      </div>
    </div>
  );
}
