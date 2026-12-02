// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet } from "@tanstack/react-router";
import { Boxes, Cpu, FolderGit2, Server, UserCog, X } from "lucide-react";
import type { ComponentType } from "react";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { WindowHostProvider, useWindowHost } from "../../../../platform/window-host-provider";
import type { SettingsPath } from "../../../../platform/window-spec";
import { SettingsPageHeader } from "./settings-page-header";

interface NavItem {
  readonly to: SettingsPath;
  readonly label: string;
  readonly icon: ComponentType<{ readonly className?: string }>;
  readonly description: string;
  readonly exact?: boolean;
}

const NAV_ITEMS: readonly NavItem[] = [
  {
    to: "/settings",
    label: "General",
    icon: Server,
    description: "Cluster overview, daemon health, and runtime availability.",
    exact: true,
  },
  {
    to: "/settings/accounts",
    label: "Accounts",
    icon: UserCog,
    description: "Provider accounts and credentials isolated per profile.",
  },
  {
    to: "/settings/agents",
    label: "Agents",
    icon: Cpu,
    description: "ACP entrypoints and PTY fallbacks detected on this machine.",
  },
  {
    to: "/settings/peers",
    label: "Peers",
    icon: Boxes,
    description: "Federated daemons and the active cluster connection.",
  },
  {
    to: "/settings/worktrees",
    label: "Worktrees",
    icon: FolderGit2,
    description: "Disk footprint, dirty state, and orphaned worktrees.",
  },
];

export function SettingsWindowShell() {
  const activeClusterId = useActiveClusterId();
  const { isEmbedded, closeCurrentWindow } = useWindowHost();
  return (
    <WindowHostProvider currentWindow="settings">
      <div className="flex h-screen min-h-0 flex-col bg-background text-foreground">
        <header className="flex h-12 shrink-0 items-center justify-between gap-4 border-b border-border px-4">
          <div className="flex items-center gap-2.5">
            <span className="flex size-6 items-center justify-center rounded-md bg-primary text-[11px] font-semibold text-primary-foreground">
              S
            </span>
            <h1 className="text-[13px] font-semibold tracking-tight">Settings</h1>
          </div>
          <div className="flex items-center gap-2">
            <Badge variant={activeClusterId === LOCAL_CLUSTER_ID ? "muted" : "outline"}>
              {activeClusterId}
            </Badge>
            {isEmbedded ? (
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label="Close settings"
                onClick={closeCurrentWindow}
              >
                <X className="size-4" />
              </Button>
            ) : null}
          </div>
        </header>

        <div className="flex min-h-0 flex-1 flex-col md:flex-row md:overflow-hidden">
          <aside className="shrink-0 border-b border-border bg-sidebar md:w-[220px] md:border-r md:border-b-0">
            <nav
              aria-label="Settings sections"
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
            <div className="hidden px-4 pt-3 md:block">
              <p className="text-[10px] leading-relaxed text-muted-foreground/70">
                Soramux keeps cluster and provider settings out of your workspace.
              </p>
            </div>
          </aside>

          <main className="min-h-0 min-w-0 flex-1 overflow-y-auto">
            <div className="mx-auto w-full max-w-3xl px-5 py-5 sm:px-8">
              <SettingsPageHeader />
              <Outlet />
            </div>
          </main>
        </div>
      </div>
    </WindowHostProvider>
  );
}
