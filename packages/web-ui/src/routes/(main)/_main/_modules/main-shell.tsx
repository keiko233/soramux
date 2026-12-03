// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  createContext,
  useCallback,
  useContext,
  useMemo,
  useState,
  type CSSProperties,
  type ReactNode,
} from "react";
import DangerCircle from "~icons/solar/danger-circle-linear";
import { useClusterInfo } from "../../../../api/cluster";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import { SidebarProvider } from "../../../../components/ui/sidebar";
import { TooltipProvider } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";
import { AddProjectDialog, type ProjectPickerMode } from "./add-project-dialog";
import { ProjectSidebar } from "./project-sidebar";
import { QuotaDialog } from "./quota-dialog";
import { useSidebarCollapsed } from "./use-sidebar-collapsed";

interface MainShellContextValue {
  readonly sidebarCollapsed: boolean;
  readonly toggleSidebar: () => void;
  readonly openProjectPicker: (mode?: ProjectPickerMode) => void;
}

const MainShellContext = createContext<MainShellContextValue | undefined>(undefined);

export function useMainShell(): MainShellContextValue {
  const context = useContext(MainShellContext);
  if (context === undefined) {
    throw new Error("useMainShell must be used within MainShell");
  }
  return context;
}

function DaemonOfflineBanner() {
  const cluster = useClusterInfo();
  if (!cluster.isError) {
    return null;
  }
  return (
    <div role="alert" className="flex shrink-0 items-center gap-3 bg-s2 px-3 py-2">
      <DangerCircle className="size-4 shrink-0 text-err" aria-hidden="true" />
      <div className="flex min-w-0 flex-1 flex-col">
        <span className="text-[13px] leading-5 font-medium text-tx">
          {m.sidebar_daemon_offline()}
        </span>
        <span className="truncate text-xs leading-4 text-tx3">{m.shell_daemon_offline_hint()}</span>
      </div>
      <Button size="sm" onClick={() => void cluster.refetch()}>
        {m.shell_retry_now()}
      </Button>
    </div>
  );
}

export function MainShell({
  selectedSessionId,
  onNewSession,
  children,
  className,
}: {
  readonly selectedSessionId?: string;
  readonly onNewSession: (projectId?: string) => void;
  readonly children: ReactNode;
  readonly className?: string;
}) {
  const sidebar = useSidebarCollapsed();
  const [addProjectOpen, setAddProjectOpen] = useState(false);
  const [projectPickerMode, setProjectPickerMode] = useState<ProjectPickerMode>("list");
  const [quotaOpen, setQuotaOpen] = useState(false);
  const openProjectPicker = useCallback((mode: ProjectPickerMode = "list") => {
    setProjectPickerMode(mode);
    setAddProjectOpen(true);
  }, []);
  const context = useMemo<MainShellContextValue>(
    () => ({
      sidebarCollapsed: sidebar.collapsed,
      toggleSidebar: sidebar.toggle,
      openProjectPicker,
    }),
    [openProjectPicker, sidebar.collapsed, sidebar.toggle],
  );

  return (
    <TooltipProvider delayDuration={250}>
      <MainShellContext.Provider value={context}>
        <SidebarProvider
          open={!sidebar.collapsed}
          style={{ "--sidebar-width": "var(--spacing-sidebar)" } as CSSProperties}
          className={cn(
            "relative flex h-screen min-h-0 overflow-hidden bg-background text-foreground",
            className,
          )}
        >
          <ProjectSidebar
            collapsed={sidebar.collapsed}
            onToggle={sidebar.toggle}
            onNewSession={onNewSession}
            onAddProject={() => openProjectPicker("list")}
            onOpenQuota={() => setQuotaOpen(true)}
            {...(selectedSessionId === undefined ? {} : { selectedSessionId })}
          />
          <main className="flex min-h-0 min-w-0 flex-1 flex-col">
            <DaemonOfflineBanner />
            {children}
          </main>
        </SidebarProvider>
      </MainShellContext.Provider>
      <AddProjectDialog
        open={addProjectOpen}
        initialMode={projectPickerMode}
        onOpenChange={setAddProjectOpen}
      />
      <QuotaDialog open={quotaOpen} onOpenChange={setQuotaOpen} />
    </TooltipProvider>
  );
}
