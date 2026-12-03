// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus } from "@soramux/proto-ts";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useMemo, useState, type KeyboardEvent } from "react";
import ArrowLeft from "~icons/solar/arrow-left-linear";
import ChatRound from "~icons/solar/chat-round-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import ChevronRight from "~icons/solar/alt-arrow-right-linear";
import Folder from "~icons/solar/folder-2-linear";
import FolderOpen from "~icons/solar/folder-open-linear";
import FolderPlus from "~icons/solar/folder-plus-linear";
import GitBranch from "~icons/solar/git-branch-linear";
import Home from "~icons/solar/home-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Search from "~icons/solar/magnifer-linear";
import X from "~icons/solar/close-linear";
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
import { Switch } from "../../../../components/ui/switch";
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
import { m } from "../../../../paraglide/messages.js";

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
        className="max-w-[720px] gap-0 overflow-hidden p-0 sm:max-w-[720px]"
      >
        <DialogTitle className="sr-only">{m.project_picker_title()}</DialogTitle>
        <DialogDescription className="sr-only">{m.project_picker_description()}</DialogDescription>
        {open ? (
          <ProjectPickerBody initialMode={initialMode} onClose={() => onOpenChange(false)} />
        ) : null}
      </DialogContent>
    </Dialog>
  );
}

function MachineStatusDot({ online }: { readonly online: boolean }) {
  return (
    <span className={cn("size-1.5 shrink-0", online ? "bg-ok" : "bg-idle")} aria-hidden="true" />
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
    (openTargetPath.length > 0 ? pathBasename(openTargetPath) : m.project_picker_folder_fallback());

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

  return mode === "list" ? (
    <Command shouldFilter={false} className="bg-s1 p-0">
      <div className="flex flex-col gap-4 px-6 pt-6 pb-4">
        <div className="flex items-center gap-2">
          <h2 className="flex-1 text-base leading-6 font-semibold text-foreground">
            {m.project_picker_title()}
          </h2>
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={m.ui_close()}
            onClick={onClose}
          >
            <X className="size-4" />
          </Button>
        </div>
        <p className="text-[13px] leading-5 text-tx3 text-pretty">
          {m.project_picker_description()}
        </p>
      </div>

      <div className="flex flex-col gap-3 px-6 pb-4">
        <div
          role="group"
          aria-label={m.project_picker_machines_aria()}
          className="flex flex-wrap self-start"
        >
          {machines.map((machine) => {
            const selected = machine.clusterId === pickerClusterId;
            return (
              <button
                key={machine.clusterId}
                type="button"
                disabled={!machine.online}
                aria-pressed={selected}
                onClick={() => handleSelectMachine(machine.clusterId)}
                className={cn(
                  "inline-flex h-6 items-center gap-2 px-3 text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-45",
                  selected
                    ? "bg-ac text-ac-ink"
                    : "bg-s2 text-tx2 hover:bg-s3 hover:text-foreground",
                )}
              >
                <MachineStatusDot online={machine.online} />
                <span className="max-w-40 truncate">{machine.displayName}</span>
                <span
                  className={cn(
                    "max-w-28 truncate text-[11px] tabular-nums",
                    selected ? "text-ac-ink/65" : "text-tx3",
                  )}
                >
                  {machine.isLocal
                    ? m.common_this_machine()
                    : machine.online
                      ? (machine.description.split(" · ").at(-1) ?? m.common_peer())
                      : m.common_offline()}
                </span>
              </button>
            );
          })}
        </div>

        <label
          htmlFor="picker-search"
          className="flex h-9 items-center gap-2.5 bg-s1 px-3 shadow-[inset_0_-2px_0_var(--ac)] [&_[data-slot=command-input-wrapper]]:min-w-0 [&_[data-slot=command-input-wrapper]]:flex-1 [&_[data-slot=command-input-wrapper]]:p-0 [&_[data-slot=input-group]]:!h-full [&_[data-slot=input-group]]:!bg-transparent [&_[data-slot=input-group-addon]]:pr-1 [&_[data-slot=input-group-addon]]:pl-0"
        >
          <span className="sr-only">{m.project_picker_filter_projects_sr()}</span>
          <CommandInput
            id="picker-search"
            value={search}
            onValueChange={setSearch}
            placeholder={m.project_picker_filter_projects_placeholder()}
            className="h-full text-sm text-foreground placeholder:text-tx3"
          />
          <Kbd>esc</Kbd>
        </label>
      </div>

      <CommandList className="max-h-[440px] p-0">
        <CommandEmpty className="px-6 py-6 text-left text-xs text-tx3">
          {projectsQuery.isPending
            ? m.project_picker_loading()
            : m.project_picker_no_matching({ machine: machineName })}
        </CommandEmpty>

        {isDirectPathQuery(search) ? (
          <CommandGroup heading={m.project_picker_folders_heading()} className="p-0 px-2">
            <CommandItem
              value={`browse-path:${search}`}
              onSelect={() => enterBrowseAt(search.trim())}
              className="min-h-10 gap-2.5 px-3 text-xs data-[selected=true]:bg-s3"
            >
              <FolderOpen className="size-4 text-tx2" />
              <span className="min-w-0 flex-1 truncate">
                {m.project_picker_browse_on({ path: search.trim(), machine: machineName })}
              </span>
            </CommandItem>
          </CommandGroup>
        ) : null}

        <CommandGroup
          heading={m.project_picker_recent_on({ machine: machineName })}
          className="p-0 px-2"
        >
          {projectsQuery.isError ? (
            <p className="px-3 py-2 text-xs text-err">
              {describeConnectError(projectsQuery.error)}
            </p>
          ) : null}
          {filteredProjects.map((project) => {
            const running = runningSessionsByProject.get(project.projectId) ?? 0;
            const meta =
              running > 0
                ? running === 1
                  ? m.project_picker_running_one({ count: running })
                  : m.project_picker_running_other({ count: running })
                : formatProjectRecency(project.lastUsedUnixMs, nowMs);
            return (
              <CommandItem
                key={project.projectId}
                value={`${project.projectId}:${project.name}`}
                onSelect={() => commitSelection(project.projectId, pickerClusterId)}
                className="min-h-[52px] gap-3 px-3 data-[selected=true]:bg-s3"
              >
                <Folder className="size-[18px] shrink-0 text-tx2" />
                <span className="flex min-w-0 flex-1 flex-col">
                  <span className="truncate text-[13px] leading-5 font-medium text-foreground">
                    {project.name}
                  </span>
                  <span className="truncate font-mono text-xs text-tx3">{project.repoRoot}</span>
                </span>
                {running > 0 ? (
                  <span className="inline-flex shrink-0 items-center gap-1 text-[11px] text-ok">
                    <span className="size-1.5 bg-ok pulse-dot" aria-hidden="true" />
                    {meta}
                  </span>
                ) : (
                  <span className="w-14 shrink-0 text-right text-xs tabular-nums text-tx3">
                    {meta}
                  </span>
                )}
                <Kbd className="opacity-0 group-data-[selected=true]/command-item:opacity-100">
                  ⏎
                </Kbd>
              </CommandItem>
            );
          })}
          {!projectsQuery.isPending && !projectsQuery.isError && filteredProjects.length === 0 ? (
            <p className="px-3 py-3 text-xs text-tx3">
              {m.project_picker_no_recent({ machine: machineName })}
            </p>
          ) : null}
        </CommandGroup>

        <CommandSeparator className="mx-6 my-2 h-px bg-bg" />

        <CommandGroup heading={m.project_picker_actions()} className="p-0 px-2">
          <CommandItem
            value="action:open-folder"
            onSelect={() => enterBrowseAt("")}
            className="min-h-10 gap-3 px-3 data-[selected=true]:bg-s3"
          >
            <FolderPlus className="size-[18px] text-tx2" />
            <span className="flex-1 text-[13px]">
              {m.project_picker_open_folder({ machine: machineName })}
            </span>
            <Kbd>⌘O</Kbd>
          </CommandItem>
          <CommandItem
            value="action:no-project"
            onSelect={() => commitSelection(NO_PROJECT_SENTINEL, pickerClusterId)}
            className="min-h-10 gap-3 px-3 data-[selected=true]:bg-s3"
          >
            <ChatRound className="size-[18px] text-tx2" />
            <span className="flex-1 text-[13px]">
              {m.project_picker_no_project_chat({ machine: machineName })}
            </span>
          </CommandItem>
        </CommandGroup>
      </CommandList>

      <div className="flex items-center justify-between gap-3 bg-s2 px-6 py-4">
        <div className="flex items-center gap-4 text-xs text-tx3">
          <span className="inline-flex items-center gap-1.5">
            <Kbd>↑↓</Kbd> {m.project_picker_navigate()}
          </span>
          <span className="inline-flex items-center gap-1.5">
            <Kbd>⏎</Kbd> {m.project_picker_select()}
          </span>
          <span className="inline-flex items-center gap-1.5">
            <Kbd>⌘O</Kbd> {m.project_picker_browse_shortcut()}
          </span>
        </div>
        <Button type="button" onClick={onClose}>
          {m.project_picker_cancel()}
        </Button>
      </div>
    </Command>
  ) : (
    <div className="flex flex-col bg-s1">
      <div className="flex flex-col gap-1 px-6 pt-6 pb-4">
        <div className="flex items-center gap-2">
          <Button
            type="button"
            variant="ghost"
            size="sm"
            onClick={() => {
              setMode("list");
              setSearch("");
              setActionError(undefined);
            }}
            className="-ml-2 text-tx2"
          >
            <ArrowLeft className="size-3.5" />
            {m.project_picker_back_to_projects()}
          </Button>
          <span className="flex-1" />
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={m.ui_close()}
            onClick={onClose}
          >
            <X className="size-4" />
          </Button>
        </div>
        <h2 className="text-base leading-6 font-semibold text-foreground">
          {m.project_picker_select_folder()}
        </h2>
      </div>

      <div className="flex flex-col gap-3 px-6 pb-3">
        <div
          className="flex flex-wrap items-center gap-1.5"
          aria-label={m.project_picker_path_aria()}
        >
          <Button
            type="button"
            variant="ghost"
            size="icon-sm"
            aria-label={m.project_picker_return_home()}
            onClick={() => {
              setBrowsePath("");
              setSelectedFolderPath(undefined);
              setActionError(undefined);
            }}
          >
            <Home className="size-3.5" />
          </Button>
          {breadcrumbs
            .filter((crumb) => crumb.label !== "~")
            .map((crumb, index, visible) => {
              const isLast = index === visible.length - 1;
              return (
                <span key={crumb.path} className="inline-flex shrink-0 items-center gap-1.5">
                  {index > 0 ? <span className="text-xs text-tx3">/</span> : null}
                  <button
                    type="button"
                    disabled={!crumb.clickable || isLast}
                    onClick={() => {
                      setBrowsePath(crumb.path);
                      setSelectedFolderPath(undefined);
                      setActionError(undefined);
                    }}
                    className={cn(
                      "inline-flex h-6 items-center px-2 text-xs font-medium transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                      isLast
                        ? "bg-s3 text-foreground"
                        : crumb.clickable
                          ? "bg-s2 text-tx2 hover:bg-s3 hover:text-foreground"
                          : "cursor-default bg-s2 text-tx3 opacity-60",
                    )}
                  >
                    {crumb.label}
                  </button>
                </span>
              );
            })}
          <span className="flex-1" />
          <Popover open={machinesOpen} onOpenChange={setMachinesOpen}>
            <PopoverTrigger asChild>
              <button
                type="button"
                className="inline-flex h-6 items-center gap-1.5 px-2 text-xs text-tx3 transition-colors hover:bg-s2 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
              >
                {m.project_picker_on_machine({ machine: machineName })}
                <ChevronDown className="size-3" />
              </button>
            </PopoverTrigger>
            <PopoverContent align="end" sideOffset={6} className="w-72 p-1">
              <div role="listbox" aria-label={m.project_picker_machines_aria()}>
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
                        "flex min-h-7 w-full items-center gap-2.5 px-2 text-left text-[13px] transition-colors hover:bg-s4 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none",
                        selected && "bg-s4",
                        !machine.online && "cursor-not-allowed opacity-50 hover:bg-transparent",
                      )}
                    >
                      <MachineStatusDot online={machine.online} />
                      <span className="min-w-0 flex-1 truncate">{machine.displayName}</span>
                      <span className="truncate text-[11px] text-tx3">{machine.description}</span>
                    </button>
                  );
                })}
              </div>
            </PopoverContent>
          </Popover>
        </div>

        <label className="flex h-8 items-center gap-2.5 bg-s1 px-2.5">
          <Search className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
          <span className="sr-only">{m.project_picker_filter_folders_sr()}</span>
          <input
            type="text"
            autoFocus
            value={search}
            onChange={(event) => setSearch(event.target.value)}
            onKeyDown={handleBrowseSearchKeyDown}
            placeholder={m.project_picker_filter_folders_placeholder()}
            className="h-full min-w-0 flex-1 bg-transparent text-[13px] text-foreground outline-none placeholder:text-tx3"
          />
        </label>
      </div>

      <div
        role="listbox"
        aria-label={m.project_picker_folder_aria({
          path: browseQuery.data?.currentPath || machineName,
        })}
        className="h-80 overflow-y-auto px-4 pb-2"
      >
        {browseQuery.isPending ? (
          <div className="flex items-center justify-center gap-2 py-12 text-xs text-tx3">
            <Loader2 className="size-4 animate-spin" />
            <span>{m.project_picker_loading_folders()}</span>
          </div>
        ) : null}

        {browseQuery.isError ? (
          <div className="flex flex-col items-center gap-2.5 px-4 py-10 text-center">
            <p className="text-xs text-err">{describeConnectError(browseQuery.error)}</p>
            <Button
              type="button"
              variant="secondary"
              size="sm"
              onClick={() => {
                setBrowsePath("");
                setSelectedFolderPath(undefined);
              }}
            >
              {m.project_picker_return_home()}
            </Button>
          </div>
        ) : null}

        {!browseQuery.isPending && !browseQuery.isError && filteredFolders.length === 0 ? (
          <p className="px-3 py-10 text-center text-xs text-tx3">
            {search.trim().length > 0
              ? m.project_picker_no_subfolders_matching({ query: search.trim() })
              : m.project_picker_no_subfolders()}
          </p>
        ) : null}

        {!browseQuery.isPending && !browseQuery.isError ? (
          <div className="flex flex-col gap-px">
            {browseQuery.data?.parentPath ? (
              <button
                type="button"
                onClick={() => {
                  setBrowsePath(browseQuery.data.parentPath);
                  setSelectedFolderPath(undefined);
                  setActionError(undefined);
                }}
                className="flex h-[38px] w-full items-center gap-2.5 px-3 text-left text-xs text-tx3 transition-colors hover:bg-s2 hover:text-foreground"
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
                    "flex h-[38px] w-full items-center gap-2.5 px-3 transition-colors hover:bg-s2",
                    selected && "bg-s3",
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
                    <Folder className="size-4 shrink-0 text-tx2" />
                    <span className="min-w-0 flex-1 truncate text-[13px] text-foreground">
                      {entry.name}
                    </span>
                    {entry.name.startsWith(".") ? (
                      <span className="inline-flex h-4 items-center bg-s3 px-1 text-[11px] text-tx3">
                        {m.project_picker_hidden()}
                      </span>
                    ) : null}
                    {entry.isGitRepo ? (
                      <span className="inline-flex shrink-0 items-center gap-1 text-[11px] text-ok">
                        <GitBranch className="size-3" />
                        {entry.gitBranch}
                      </span>
                    ) : null}
                  </button>
                  <button
                    type="button"
                    aria-label={m.project_picker_open_dir_aria({ name: entry.name })}
                    title={m.project_picker_browse_inside({ name: entry.name })}
                    onClick={() => {
                      setBrowsePath(entry.path);
                      setSearch("");
                      setSelectedFolderPath(undefined);
                      setActionError(undefined);
                    }}
                    className="flex size-7 shrink-0 items-center justify-center text-tx3 transition-colors hover:bg-s4 hover:text-foreground"
                  >
                    <ChevronRight className="size-3.5" />
                  </button>
                </div>
              );
            })}
          </div>
        ) : null}
      </div>

      <div className="flex items-center gap-2.5 px-6 py-2.5">
        <Switch
          checked={includeHidden}
          onCheckedChange={setIncludeHidden}
          aria-label={m.project_picker_show_hidden()}
        />
        <span className="text-[13px] text-tx2">{m.project_picker_show_hidden()}</span>
        <span className="flex-1" />
        {activeFolderEntry?.isGitRepo === true ? (
          <span className="inline-flex items-center gap-1 text-[11px] text-ok">
            <GitBranch className="size-3" />
            {m.project_picker_git_repo()}
          </span>
        ) : null}
      </div>

      {actionError !== undefined ? (
        <div role="alert" className="flex items-start gap-2 bg-err-soft px-6 py-2 text-xs text-err">
          <span className="min-w-0 flex-1">{actionError}</span>
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label={m.common_dismiss_error()}
            onClick={() => setActionError(undefined)}
            className="size-5 shrink-0 text-err hover:text-err"
          >
            <X className="size-3.5" />
          </Button>
        </div>
      ) : null}

      <div className="flex items-center justify-between gap-3 bg-s2 px-6 py-4">
        <div className="flex min-w-0 flex-col">
          <span className="text-[11px] leading-4 text-tx3">{m.project_picker_open_label()}</span>
          <span className="truncate font-mono text-xs text-foreground" title={openTargetPath}>
            {openTargetPath || m.project_picker_select_folder()}
          </span>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          <Button
            type="button"
            variant="default"
            onClick={() => {
              setMode("list");
              setActionError(undefined);
            }}
          >
            {m.project_picker_cancel()}
          </Button>
          <Button
            type="button"
            variant="primary"
            disabled={openTargetPath.length === 0 || registerProject.isPending}
            onClick={() => void handleOpenFolder()}
          >
            {registerProject.isPending ? (
              <>
                <Loader2 className="size-3.5 animate-spin" />
                {m.project_picker_opening()}
              </>
            ) : (
              m.project_picker_open_target({ name: openTargetName })
            )}
          </Button>
        </div>
      </div>
    </div>
  );
}
