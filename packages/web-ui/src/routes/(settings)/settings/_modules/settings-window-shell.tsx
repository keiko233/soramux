// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet, useRouterState } from "@tanstack/react-router";
import type { ComponentType } from "react";
import Boxes from "~icons/solar/layers-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import Server from "~icons/solar/server-square-linear";
import Bot from "~icons/solar/bot-linear";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { Badge } from "../../../../components/ui/badge";
import { cn } from "../../../../components/ui/cn";
import { m } from "../../../../paraglide/messages.js";
import { WindowHostProvider, useWindowHost } from "../../../../platform/window-host-provider";
import type { SettingsPath } from "../../../../platform/window-spec";
import { SettingsPageHeader } from "./settings-page-header";

interface NavItem {
  readonly to: SettingsPath;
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
];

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
  const { isEmbedded } = useWindowHost();
  const pathname = useRouterState({ select: (state) => state.location.pathname });
  const wide =
    pathname === "/settings/accounts" ||
    pathname === "/settings/accounts/new" ||
    pathname === "/settings/agents";
  return (
    <div className="flex h-screen min-h-0 flex-col bg-background text-foreground">
      {/* Embedded in the main window's dialog, the dialog chrome provides the
          title bar and close button; only a standalone window draws its own. */}
      {isEmbedded ? null : (
        <header className="flex h-10 shrink-0 items-center gap-2.5 border-b border-border px-3.5">
          <span className="flex size-6 items-center justify-center rounded-md bg-primary text-[11px] font-semibold text-primary-foreground">
            S
          </span>
          <h1 className="text-[13px] font-semibold tracking-tight">{m.settings_title()}</h1>
        </header>
      )}

      <div className="flex min-h-0 flex-1 flex-col md:flex-row md:overflow-hidden">
        <aside className="shrink-0 border-b border-border bg-sidebar md:w-[220px] md:border-r md:border-b-0">
          <nav
            aria-label={m.settings_sections_aria()}
            className="flex gap-1 overflow-x-auto p-2 md:flex-col md:gap-0.5 md:p-3"
          >
            {NAV_ITEMS.map((item) => {
              const Icon = item.icon;
              return (
                <Link
                  key={item.to}
                  to={item.to}
                  activeOptions={item.exact ? { exact: true } : { exact: false }}
                  className={cn(
                    "flex h-9 shrink-0 items-center gap-2 rounded-md px-2.5 text-[13px] whitespace-nowrap text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-foreground md:h-8",
                    "focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                  )}
                  activeProps={{
                    className: "bg-sidebar-accent font-medium text-foreground",
                  }}
                >
                  <Icon className="size-4 shrink-0" />
                  <span className="truncate">{item.label}</span>
                </Link>
              );
            })}
          </nav>
          <div className="hidden flex-col items-start gap-2 px-4 pt-3 md:flex">
            <Badge variant={activeClusterId === LOCAL_CLUSTER_ID ? "muted" : "outline"}>
              {activeClusterId}
            </Badge>
            <p className="text-[10px] leading-relaxed text-muted-foreground/70">
              {m.settings_sidebar_note()}
            </p>
          </div>
        </aside>

        <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
          <div className={cn("mx-auto w-full px-5 py-5 sm:px-8", wide ? "max-w-5xl" : "max-w-3xl")}>
            <SettingsPageHeader />
            <Outlet />
          </div>
        </main>
      </div>
    </div>
  );
}
