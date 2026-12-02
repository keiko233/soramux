// SPDX-License-Identifier: AGPL-3.0-or-later

import { Link, Outlet } from "@tanstack/react-router";
import { ArrowLeft, Boxes, Cpu, FolderGit2, Server, UserCog, X } from "lucide-react";
import type { ComponentType } from "react";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { Separator } from "../../../../components/ui/separator";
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
      <div className="flex h-screen min-h-0 flex-col bg-background text-foreground">
        <header className="flex h-14 shrink-0 items-center justify-between gap-4 px-4">
          <div className="flex items-center gap-2">
            <span className="flex size-7 items-center justify-center rounded-md bg-primary text-xs font-semibold text-primary-foreground">
              S
            </span>
            <h1 className="text-sm font-semibold tracking-tight">Settings</h1>
          </div>
          <div className="flex items-center gap-1.5">
            {!isEmbedded ? (
              <Button variant="ghost" size="sm" onClick={closeCurrentWindow}>
                <ArrowLeft />
                Back to workspace
              </Button>
            ) : null}
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label="Close settings"
              onClick={closeCurrentWindow}
            >
              <X />
            </Button>
          </div>
        </header>

        <div className="grid min-h-0 flex-1 grid-cols-[13rem_minmax(0,1fr)] overflow-hidden border-t border-border">
          <aside className="flex min-h-0 flex-col justify-between bg-sidebar p-3">
            <nav aria-label="Settings sections" className="flex flex-col gap-0.5">
              {NAV_ITEMS.map((item) => {
                const Icon = item.icon;
                return (
                  <Link
                    key={item.to}
                    to={item.to}
                    activeOptions={item.exact ? { exact: true } : { exact: false }}
                    className={cn(
                      "flex items-center gap-2 rounded-md px-2.5 py-2 text-[13px] text-muted-foreground transition-colors hover:bg-sidebar-accent hover:text-foreground",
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

            <div className="px-1">
              <Separator className="mb-3" />
              <p className="text-[10px] uppercase tracking-wide text-muted-foreground">
                Active cluster
              </p>
              <div className="mt-1.5">
                <Badge variant={activeClusterId === LOCAL_CLUSTER_ID ? "muted" : "outline"}>
                  {activeClusterId}
                </Badge>
              </div>
            </div>
          </aside>

          <main className="min-h-0 min-w-0 overflow-auto bg-background px-8 py-6">
            <div className="mx-auto max-w-3xl">
              <Outlet />
            </div>
          </main>
        </div>
      </div>
    </WindowHostProvider>
  );
}
