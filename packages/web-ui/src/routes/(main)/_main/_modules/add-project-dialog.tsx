// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import {
  ArrowLeft,
  BookOpen,
  Check,
  ChevronDown,
  ChevronRight,
  Eye,
  EyeOff,
  Folder,
  FolderOpen,
  GitBranch,
  Loader2,
  Search,
  X,
} from "lucide-react";
import { useEffect, useMemo, useState, type KeyboardEvent } from "react";
import { useClusterInfo, useLocalPeers } from "../../../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../../../api/cluster-selection";
import { describeConnectError } from "../../../../api/errors";
import { useSessions } from "../../../../api/sessions";
import { useBrowseHostDirectory, useProjects, useRegisterProject } from "../../../../api/workspace";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  Command,
  CommandEmpty,
  CommandGroup,
  CommandInput,
  CommandItem,
  CommandList,
  CommandSeparator,
} from "../../../../components/ui/command";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogTitle,
} from "../../../../components/ui/dialog";
import { Kbd } from "../../../../components/ui/kbd";
import { Popover, PopoverContent, PopoverTrigger } from "../../../../components/ui/popover";
import {
  invalidateAcrossWindows,
  switchClusterAcrossWindows,
} from "../../../../platform/use-window-lifecycle";
import {
  buildMachineOptions,
  buildPathBreadcrumbs,
  filterHostDirs,
  filterProjectsForPicker,
  formatProjectRecency,
  isDirectPathQuery,
  NO_PROJECT_SENTINEL,
  pathBasename,
} from "./project-picker-state";

export type ProjectPickerMode = "list" | "browse";

export interface AddProjectDialogProps {
  readonly open: boolean;
  readonly initialMode?: ProjectPickerMode;
  readonly onOpenChange: (open: boolean) => void;
}

export function AddProjectDialog({
  open,
  initialMode = "list",
  onOpenChange,
}: AddProjectDialogProps) {
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent
        showCloseButton={false}
        className="max-w-[620px] gap-0 overflow-hidden p-0 sm:max-w-[620px]"
      >
        <DialogTitle className="sr-only">Choose where to work</DialogTitle>
        <DialogDescription className="sr-only">
          Pick a machine, select a recent project, browse folders on the host, or start without a
          project.
        </DialogDescription>
        {open ? (
          <ProjectPickerBody initialMode={initialMode} onClose={() => onOpenChange(false)} />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function ProjectPickerBody({
  initialMode,
  onClose,
}: {
  readonly initialMode: ProjectPickerMode;
  readonly onClose: () => void;
}) {
  const navigate = useNavigate();
  const activeClusterId = useActiveClusterId();
  const localPeers = useLocalPeers();
  const localClusterInfo = useClusterInfo(LOCAL_CLUSTER_ID);

  const [mode, setMode] = useState<ProjectPickerMode>(initialMode);
  const [pickerClusterId, setPickerClusterId] = useState<string>(activeClusterId);
  const [machinesOpen, setMachinesOpen] = useState(false);
  const [search, setSearch] = useState("");
  const [browsePath, setBrowsePath] = useState("");
  const [includeHidden, setIncludeHidden] = useState(false);
  const [selectedFolderPath, setSelectedFolderPath] = useState<string | undefined>(undefined);
  const [actionError, setActionError] = useState<string | undefined>(undefined);
  const [nowMs] = useState<number>(() => Date.now());

  // `⌘O` / `Ctrl+O` opens host folder browse mode from list mode.
  useEffect(() => {
    const onKeyDown = (event: globalThis.KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "o") {
        event.preventDefault();
        setMode("browse");
        setMachinesOpen(false);
        setActionError(undefined);
      }
    };
    globalThis.window?.addEventListener("keydown", onKeyDown);
    return () => {
      globalThis.window?.removeEventListener("keydown", onKeyDown);
    };
  }, []);

  const machines = useMemo(
    () =>
      buildMachineOptions(
        localPeers.data?.self ?? localClusterInfo.data?.self,
        localPeers.data?.peers ?? [],
      ),
    [localClusterInfo.data?.self, localPeers.data?.peers, localPeers.data?.self],
  );

  const activeMachine = useMemo(
    () => machines.find((machine) => machine.clusterId === pickerClusterId) ?? machines[0],
    [machines, pickerClusterId],
  );
  const machineName = activeMachine?.displayName ?? pickerClusterId;
  const localSelfClusterId =
    localPeers.data?.self?.clusterId ?? localClusterInfo.data?.self?.clusterId;

  const projectsQuery = useProjects(pickerClusterId);
  const sessionsQuery = useSessions(false, pickerClusterId);
  const browseQuery = useBrowseHostDirectory(browsePath, {
    includeHidden,
    clusterId: pickerClusterId,
    enabled: mode === "browse",
  });
  const registerProject = useRegisterProject(pickerClusterId);

  const runningSessionsByProject = useMemo(() => {
    const counts = new Map<string, number>();
    for (const session of sessionsQuery.data?.sessions ?? []) {
      if (
        session.projectId.length > 0 &&
        (session.status === SessionStatus.RUNNING ||
          session.status === SessionStatus.STARTING ||
          session.status === SessionStatus.WAITING_ASK)
      ) {
        counts.set(session.projectId, (counts.get(session.projectId) ?? 0) + 1);
      }
    }
    return counts;
  }, [sessionsQuery.data?.sessions]);

  const filteredProjects = useMemo(
    () =>
      filterProjectsForPicker(projectsQuery.data?.projects ?? [], {
        clusterId: pickerClusterId,
        ...(localSelfClusterId === undefined ? {} : { localSelfClusterId }),
        query: search,
      }),
    [localSelfClusterId, pickerClusterId, projectsQuery.data?.projects, search],
  );

  const filteredFolders = useMemo(
    () => filterHostDirs(browseQuery.data?.entries ?? [], search),
    [browseQuery.data?.entries, search],
  );

  const breadcrumbs = useMemo(
    () =>
      buildPathBreadcrumbs(
        browseQuery.data?.currentPath ?? "",
        browseQuery.data?.homePath ?? "",
        browseQuery.data?.allowedRoots ?? [],
      ),
    [browseQuery.data?.allowedRoots, browseQuery.data?.currentPath, browseQuery.data?.homePath],
  );

  const activeFolderEntry = useMemo(
    () => filteredFolders.find((entry) => entry.path === selectedFolderPath),
    [filteredFolders, selectedFolderPath],
  );

  const openTargetPath = activeFolderEntry?.path ?? browseQuery.data?.currentPath ?? "";
  const openTargetName =
    activeFolderEntry?.name ??
    (openTargetPath.length > 0 ? pathBasename(openTargetPath) : "folder");

  const handleSelectMachine = (clusterId: string) => {
    setPickerClusterId(clusterId);
    setMachinesOpen(false);
    setBrowsePath("");
    setSelectedFolderPath(undefined);
    setActionError(undefined);
  };

  const commitSelection = (projectId: string | typeof NO_PROJECT_SENTINEL, clusterId: string) => {
    switchClusterAcrossWindows(clusterId);
    void navigate({
      to: "/",
      search: { project: projectId, machine: clusterId },
    });
    onClose();
  };

  const handleOpenFolder = async () => {
    if (openTargetPath.length === 0 || registerProject.isPending) {
      return;
    }
    setActionError(undefined);
    try {
      const registered = await registerProject.mutateAsync({
        name: openTargetName,
        repoRoot: openTargetPath,
      });
      switchClusterAcrossWindows(pickerClusterId);
      invalidateAcrossWindows("cluster");
      void navigate({
        to: "/",
        search: { project: registered.projectId, machine: pickerClusterId },
      });
      onClose();
    } catch (error) {
      setActionError(describeConnectError(error));
    }
  };

  const enterBrowseAt = (targetPath = "") => {
    setMode("browse");
    setBrowsePath(targetPath);
    setSearch("");
    setSelectedFolderPath(undefined);
    setActionError(undefined);
  };

  const handleBrowseSearchKeyDown = (event: KeyboardEvent<HTMLInputElement>) => {
    if (event.key === "Enter" && isDirectPathQuery(search)) {
      event.preventDefault();
      setBrowsePath(search.trim());
      setSearch("");
      setSelectedFolderPath(undefined);
      setActionError(undefined);
    }
  };

  const machineSwitcher = (
    <Popover open={machinesOpen} onOpenChange={setMachinesOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          aria-label={`Machine: ${machineName}`}
          className="inline-flex h-8 shrink-0 items-center gap-2 rounded-lg border border-border bg-card px-2.5 text-[13px] text-foreground transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none"
        >
          <span
            className={cn(
              "size-1.5 rounded-full",
              activeMachine?.online !== false ? "bg-success" : "bg-status-idle",
            )}
            aria-hidden="true"
          />
          <span className="max-w-36 truncate">{machineName}</span>
          <ChevronDown className="size-3.5 text-muted-foreground" />
        </button>
      </PopoverTrigger>
      <PopoverContent align="start" sideOffset={6} className="w-72 p-1">
        <div role="listbox" aria-label="Machines" className="flex flex-col gap-0.5">
          {machines.map((machine) => {
            const selected = machine.clusterId === pickerClusterId;
            return (
              <button
                key={machine.clusterId}
                type="button"
                role="option"
                aria-selected={selected}
                disabled={!machine.online}
                onClick={() => handleSelectMachine(machine.clusterId)}
                className={cn(
                  "flex w-full items-center gap-2.5 rounded-[7px] px-2 py-2 text-left transition-colors hover:bg-accent focus-visible:ring-[3px] focus-visible:ring-ring/40 focus-visible:outline-none",
                  selected && "bg-accent/60",
                  !machine.online && "cursor-not-allowed opacity-50 hover:bg-transparent",
                )}
              >
                <span
                  className={cn(
                    "size-1.5 shrink-0 rounded-full",
                    machine.online ? "bg-success" : "bg-status-idle",
                  )}
                  aria-hidden="true"
                />
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="truncate text-[13px] font-medium text-foreground">
                    {machine.displayName}
                  </span>
                  <span className="truncate text-xs text-muted-foreground">
                    {machine.description}
                  </span>
                </span>
                {selected ? <Check className="size-4 shrink-0 text-foreground" /> : null}
              </button>
            );
          })}
        </div>
      </PopoverContent>
    </Popover>
  );

  return mode === "list" ? (
    <Command shouldFilter={false} className="bg-transparent">
      <div className="flex items-center gap-2 border-b border-border px-3 py-2.5 [&_[data-slot=command-input-wrapper]]:h-8 [&_[data-slot=command-input-wrapper]]:min-w-0 [&_[data-slot=command-input-wrapper]]:flex-1 [&_[data-slot=command-input-wrapper]]:border-b-0 [&_[data-slot=command-input-wrapper]]:px-0">
        {machineSwitcher}
        <label htmlFor="picker-search" className="sr-only">
          Search projects or type a path
        </label>
        <CommandInput
          id="picker-search"
          value={search}
          onValueChange={setSearch}
          placeholder="Search projects, or type a path…"
          className="h-8 py-0"
        />
        <Kbd>esc</Kbd>
      </div>

      <CommandList className="max-h-[440px] p-1.5">
        <CommandEmpty>
          {projectsQuery.isPending
            ? "Loading projects…"
            : `No matching projects on ${machineName}.`}
        </CommandEmpty>

        {isDirectPathQuery(search) ? (
          <CommandGroup heading="Path">
            <CommandItem
              value={`browse-path:${search}`}
              onSelect={() => enterBrowseAt(search.trim())}
              className="h-10 rounded-lg px-2"
            >
              <FolderOpen className="size-4 text-muted-foreground" />
              <span className="min-w-0 flex-1 truncate">
                Browse <span className="font-mono">{search.trim()}</span> on {machineName}…
              </span>
            </CommandItem>
          </CommandGroup>
        ) : null}

        <CommandGroup heading={`Recent on ${machineName}`}>
          {projectsQuery.isError ? (
            <p className="px-2 py-2 text-xs text-destructive">
              {describeConnectError(projectsQuery.error)}
            </p>
          ) : null}
          {filteredProjects.map((project) => {
            const running = runningSessionsByProject.get(project.projectId) ?? 0;
            const meta =
              running > 0
                ? `${running} running`
                : formatProjectRecency(project.lastUsedUnixMs, nowMs);
            return (
              <CommandItem
                key={project.projectId}
                value={`${project.projectId}:${project.name}`}
                onSelect={() => commitSelection(project.projectId, pickerClusterId)}
                className="gap-2.5 rounded-lg px-2 py-2"
              >
                <span className="flex size-7 shrink-0 items-center justify-center rounded-[7px] border border-border bg-card">
                  <Folder className="size-3.5 text-muted-foreground" />
                </span>
                <span className="flex min-w-0 flex-1 flex-col gap-0.5">
                  <span className="truncate text-[13px] font-medium text-foreground">
                    {project.name}
                  </span>
                  <span className="truncate font-mono text-xs text-muted-foreground">
                    {project.repoRoot}
                  </span>
                </span>
                {meta.length > 0 ? (
                  <span className="shrink-0 text-xs text-muted-foreground">{meta}</span>
                ) : null}
              </CommandItem>
            );
          })}
          {!projectsQuery.isPending && !projectsQuery.isError && filteredProjects.length === 0 ? (
            <p className="px-2 py-3 text-xs text-muted-foreground">
              No recent projects on {machineName} yet. Open a folder below to add one.
            </p>
          ) : null}
        </CommandGroup>

        <CommandSeparator className="my-1.5" />

        <CommandGroup heading="Actions">
          <CommandItem
            value="action:open-folder"
            onSelect={() => enterBrowseAt("")}
            className="h-10 gap-2.5 rounded-lg px-2 text-[13px]"
          >
            <FolderOpen className="size-4 text-muted-foreground" />
            <span className="flex-1">Open folder on {machineName}…</span>
            <Kbd>⌘O</Kbd>
          </CommandItem>
          <CommandItem
            value="action:no-project"
            onSelect={() => commitSelection(NO_PROJECT_SENTINEL, pickerClusterId)}
            className="h-10 gap-2.5 rounded-lg px-2 text-[13px]"
          >
            <BookOpen className="size-4 text-muted-foreground" />
            <span className="flex-1">No project — just chat on {machineName}</span>
          </CommandItem>
        </CommandGroup>
      </CommandList>

      <div className="flex items-center gap-3.5 border-t border-border px-3 py-2 text-xs text-muted-foreground">
        <span className="inline-flex items-center gap-1.5">
          <Kbd>↑↓</Kbd> navigate
        </span>
        <span className="inline-flex items-center gap-1.5">
          <Kbd>⏎</Kbd> select
        </span>
        <span className="inline-flex items-center gap-1.5">
          <Kbd>⌘O</Kbd> browse folders
        </span>
      </div>
    </Command>
  ) : (
    <div className="flex flex-col">
      <div className="flex items-center gap-2 border-b border-border px-3 py-2.5">
        {machineSwitcher}
        <Search className="size-4 shrink-0 text-muted-foreground" aria-hidden="true" />
        <label htmlFor="picker-browse-filter" className="sr-only">
          Filter folders or paste a path
        </label>
        <input
          id="picker-browse-filter"
          type="text"
          autoFocus
          value={search}
          onChange={(event) => setSearch(event.target.value)}
          onKeyDown={handleBrowseSearchKeyDown}
          placeholder="Filter folders, or paste a path…"
          className="h-8 min-w-0 flex-1 bg-transparent text-sm text-foreground outline-none placeholder:text-muted-foreground"
        />
        <Kbd>esc</Kbd>
      </div>

      <div className="flex items-center gap-1 border-b border-border px-2.5 py-2 text-xs">
        <Button
          type="button"
          variant="ghost"
          size="icon-sm"
          aria-label="Back to projects"
          onClick={() => {
            setMode("list");
            setSearch("");
            setActionError(undefined);
          }}
          className="size-7 shrink-0 text-muted-foreground hover:text-foreground"
        >
          <ArrowLeft className="size-4" />
        </Button>

        <nav
          aria-label="Path"
          className="flex min-w-0 flex-1 items-center gap-0.5 overflow-x-auto font-mono text-xs text-muted-foreground"
        >
          {breadcrumbs.map((crumb, index) => {
            const isLast = index === breadcrumbs.length - 1;
            return (
              <span key={crumb.path} className="inline-flex shrink-0 items-center gap-0.5">
                {index > 0 ? <span className="text-muted-foreground/60">/</span> : null}
                <button
                  type="button"
                  disabled={!crumb.clickable || isLast}
                  onClick={() => {
                    setBrowsePath(crumb.path);
                    setSelectedFolderPath(undefined);
                    setActionError(undefined);
                  }}
                  className={cn(
                    "h-6 rounded-md px-1.5 transition-colors",
                    isLast
                      ? "text-foreground"
                      : crumb.clickable
                        ? "hover:bg-accent hover:text-foreground"
                        : "cursor-default opacity-50",
                  )}
                >
                  {crumb.label}
                </button>
              </span>
            );
          })}
        </nav>

        <Button
          type="button"
          variant="ghost"
          size="sm"
          aria-label={includeHidden ? "Hide hidden folders" : "Show hidden folders"}
          aria-pressed={includeHidden}
          onClick={() => setIncludeHidden((current) => !current)}
          className="h-7 shrink-0 gap-1 px-2 text-[11px] text-muted-foreground hover:text-foreground"
        >
          {includeHidden ? <EyeOff className="size-3.5" /> : <Eye className="size-3.5" />}
          <span>Hidden</span>
        </Button>
      </div>

      <div
        role="listbox"
        aria-label={`Folders in ${browseQuery.data?.currentPath || machineName}`}
        className="max-h-[380px] min-h-[220px] overflow-y-auto p-1.5"
      >
        {browseQuery.isPending ? (
          <div className="flex items-center justify-center gap-2 py-12 text-xs text-muted-foreground">
            <Loader2 className="size-4 animate-spin" />
            <span>Loading folders…</span>
          </div>
        ) : null}

        {browseQuery.isError ? (
          <div className="flex flex-col items-center gap-2.5 px-4 py-10 text-center">
            <p className="text-xs text-destructive">{describeConnectError(browseQuery.error)}</p>
            <Button
              type="button"
              variant="outline"
              size="sm"
              onClick={() => {
                setBrowsePath("");
                setSelectedFolderPath(undefined);
              }}
            >
              Return to home directory
            </Button>
          </div>
        ) : null}

        {!browseQuery.isPending && !browseQuery.isError && filteredFolders.length === 0 ? (
          <p className="px-3 py-10 text-center text-xs text-muted-foreground">
            {search.trim().length > 0
              ? `No subfolders matching "${search.trim()}".`
              : "No subfolders in this directory. You can still open this folder below."}
          </p>
        ) : null}

        {!browseQuery.isPending && !browseQuery.isError ? (
          <div className="flex flex-col gap-0.5">
            {browseQuery.data?.parentPath ? (
              <button
                type="button"
                onClick={() => {
                  setBrowsePath(browseQuery.data.parentPath);
                  setSelectedFolderPath(undefined);
                  setActionError(undefined);
                }}
                className="flex h-9 w-full items-center gap-2.5 rounded-[7px] px-2 text-left text-[13px] text-muted-foreground transition-colors hover:bg-accent hover:text-foreground"
              >
                <Folder className="size-4 shrink-0" />
                <span className="font-mono">..</span>
              </button>
            ) : null}

            {filteredFolders.map((entry) => {
              const selected = entry.path === selectedFolderPath;
              return (
                <div
                  key={entry.path}
                  role="option"
                  aria-selected={selected}
                  className={cn(
                    "flex h-9 w-full items-center gap-2 rounded-[7px] px-2 text-[13px] transition-colors hover:bg-accent",
                    selected && "bg-secondary text-foreground",
                  )}
                >
                  <button
                    type="button"
                    onClick={() => setSelectedFolderPath(entry.path)}
                    onDoubleClick={() => {
                      setBrowsePath(entry.path);
                      setSearch("");
                      setSelectedFolderPath(undefined);
                      setActionError(undefined);
                    }}
                    className="flex min-w-0 flex-1 items-center gap-2.5 text-left outline-none"
                  >
                    <Folder className="size-4 shrink-0 text-muted-foreground" />
                    <span className="min-w-0 flex-1 truncate">{entry.name}</span>
                    {entry.isGitRepo ? (
                      <span className="inline-flex shrink-0 items-center gap-1 rounded-[5px] border border-border px-1.5 py-0.5 text-[11px] text-foreground/85">
                        <GitBranch className="size-3 text-muted-foreground" />
                        <span>git{entry.gitBranch ? ` · ${entry.gitBranch}` : ""}</span>
                      </span>
                    ) : null}
                  </button>
                  <button
                    type="button"
                    aria-label={`Open ${entry.name} directory`}
                    title={`Browse inside ${entry.name}`}
                    onClick={() => {
                      setBrowsePath(entry.path);
                      setSearch("");
                      setSelectedFolderPath(undefined);
                      setActionError(undefined);
                    }}
                    className="flex size-7 shrink-0 items-center justify-center rounded-md text-muted-foreground transition-colors hover:bg-background/60 hover:text-foreground"
                  >
                    <ChevronRight className="size-3.5" />
                  </button>
                </div>
              );
            })}
          </div>
        ) : null}
      </div>

      {actionError !== undefined ? (
        <div
          role="alert"
          className="flex items-start gap-2 border-t border-destructive/30 bg-destructive/10 px-3 py-2 text-xs text-destructive"
        >
          <span className="min-w-0 flex-1">{actionError}</span>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label="Dismiss error"
            onClick={() => setActionError(undefined)}
            className="size-5 shrink-0 text-destructive hover:text-destructive"
          >
            <X className="size-3.5" />
          </Button>
        </div>
      ) : null}

      <div className="flex items-center gap-2 border-t border-border px-3 py-2.5">
        <span
          className="min-w-0 flex-1 truncate font-mono text-xs text-muted-foreground"
          title={openTargetPath}
        >
          {openTargetPath || "Select a folder"}
        </span>
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => {
            setMode("list");
            setActionError(undefined);
          }}
        >
          Cancel
        </Button>
        <Button
          type="button"
          size="sm"
          disabled={openTargetPath.length === 0 || registerProject.isPending}
          onClick={() => void handleOpenFolder()}
        >
          {registerProject.isPending ? (
            <>
              <Loader2 className="size-3.5 animate-spin" />
              Opening…
            </>
          ) : (
            `Open ${openTargetName}`
          )}
        </Button>
      </div>
    </div>
  );
}
