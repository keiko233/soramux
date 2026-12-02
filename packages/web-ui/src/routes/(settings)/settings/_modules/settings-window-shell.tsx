// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet } from "@tanstack/react-router";
import { ArrowLeft, Boxes, Cpu, FolderGit2, Server, UserCog } from "lucide-react";
import type { ComponentType } from "react";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { WindowHostProvider, useWindowHost } from "../../../../platform/window-host-provider";
import type { SettingsPath } from "../../../../platform/window-spec";

interface NavItem {
  readonly to: SettingsPath;
  readonly label: string;
  readonly icon: ComponentType<{ readonly className?: string }>;
  readonly exact?: boolean;
}

const NAV_ITEMS: readonly NavItem[] = [
  { to: "/settings", label: "General", icon: Server, exact: true },
  { to: "/settings/peers", label: "Federated Peers", icon: Boxes },
  { to: "/settings/agents", label: "Agents", icon: Cpu },
  { to: "/settings/accounts", label: "Accounts", icon: UserCog },
  { to: "/settings/worktrees", label: "Worktrees", icon: FolderGit2 },
];

export function SettingsWindowShell() {
  const activeClusterId = useActiveClusterId();
  const { isEmbedded, closeCurrentWindow } = useWindowHost();

  return (
    <WindowHostProvider currentWindow="settings">
      <div className="flex h-screen min-h-0 flex-col bg-surface-base text-text-primary">
        {!isEmbedded ? (
          <header className="flex h-12 shrink-0 items-center justify-between gap-4 border-b border-border bg-surface-raised px-4">
            <div className="flex items-center gap-2">
              <span className="inline-block size-3 rounded-sm bg-accent" aria-hidden="true" />
              <h1 className="text-sm font-semibold tracking-tight">Settings</h1>
            </div>
            <Button variant="ghost" size="sm" onClick={closeCurrentWindow}>
              <ArrowLeft className="size-3.5" />
              Back to Workspace
            </Button>
          </header>
        ) : null}

        <div className="grid min-h-0 flex-1 grid-cols-[13rem_minmax(0,1fr)] overflow-hidden">
          <aside className="flex min-h-0 flex-col justify-between border-r border-border bg-surface-raised p-3">
            <nav aria-label="Settings sections" className="space-y-1">
              {NAV_ITEMS.map((item) => {
                const Icon = item.icon;
                return (
                  <Link
                    key={item.to}
                    to={item.to}
                    activeOptions={item.exact ? { exact: true } : { exact: false }}
                    className="flex items-center gap-2 rounded-md border border-transparent px-2.5 py-2 text-xs text-text-secondary transition-colors hover:bg-surface-overlay hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring"
                    activeProps={{
                      className: "border-border bg-surface-overlay font-medium text-text-primary",
                    }}
                  >
                    <Icon className="size-3.5 shrink-0" />
                    <span className="truncate">{item.label}</span>
                  </Link>
                );
              })}
            </nav>

            <div className="border-t border-border pt-3">
              <p className="text-[10px] uppercase tracking-wide text-text-muted">Active Cluster</p>
              <div className="mt-1">
                <Badge tone={activeClusterId === LOCAL_CLUSTER_ID ? "neutral" : "accent"}>
                  {activeClusterId}
                </Badge>
              </div>
            </div>
          </aside>

          <main className="min-h-0 min-w-0 overflow-auto p-5">
            <Outlet />
          </main>
        </div>
      </div>
    </WindowHostProvider>
  );
}
