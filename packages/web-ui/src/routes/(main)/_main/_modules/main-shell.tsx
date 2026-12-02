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
import { SidebarProvider } from "../../../../components/ui/sidebar";
import { TooltipProvider } from "../../../../components/ui/tooltip";
import { cn } from "../../../../components/ui/cn";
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
          onOpenChange={() => sidebar.toggle()}
          style={{ "--sidebar-width": "var(--spacing-sidebar)" } as CSSProperties}
          className={cn("relative h-screen min-h-0 bg-background text-foreground", className)}
        >
          <ProjectSidebar
            collapsed={sidebar.collapsed}
            onToggle={sidebar.toggle}
            onNewSession={onNewSession}
            onAddProject={() => openProjectPicker("list")}
            onOpenQuota={() => setQuotaOpen(true)}
            {...(selectedSessionId === undefined ? {} : { selectedSessionId })}
          />
          <main className="flex min-h-0 min-w-0 flex-1 flex-col">{children}</main>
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
