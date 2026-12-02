// SPDX-License-Identifier: AGPL-3.0-or-later

import { ChevronRight, ExternalLink, File, Folder, RefreshCw } from "lucide-react";
import { useMemo, useState } from "react";
import type { GetPrStatusResponse, Session } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useGitDiff, useListDirectory, usePrStatus, useReadFile } from "../../api/workspace";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { EmptyState } from "../../components/ui/empty-state";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../components/ui/tabs";
import { cn } from "../../components/ui/cn";
import { parseUnifiedDiff } from "./diff";
import { formatPrBadge, prCiLabel, prCiTone, prStateLabel, prStateTone } from "./pr-status";

function joinPath(base: string, name: string): string {
  return base.length === 0 ? name : `${base}/${name}`;
}

function parentPath(path: string): string {
  const index = path.lastIndexOf("/");
  return index === -1 ? "" : path.slice(0, index);
}

function FileBrowser({ sessionId }: { readonly sessionId: string }) {
  const [path, setPath] = useState("");
  const [selectedFile, setSelectedFile] = useState<string | undefined>(undefined);
  const directory = useListDirectory(sessionId, path);
  const file = useReadFile(sessionId, selectedFile);

  const entries = useMemo(() => {
    const items = [...(directory.data?.entries ?? [])];
    return items.sort((left, right) => {
      if (left.isDir !== right.isDir) {
        return left.isDir ? -1 : 1;
      }
      return left.name.localeCompare(right.name);
    });
  }, [directory.data?.entries]);

  const parts = path.split("/").filter((part) => part.length > 0);

  const content = useMemo(() => {
    if (file.data === undefined || file.data.isBinary) {
      return "";
    }
    return new TextDecoder().decode(file.data.content);
  }, [file.data]);

  return (
    <div className="grid min-h-0 flex-1 gap-2 lg:grid-cols-[16rem_1fr]">
      <div className="flex min-h-0 flex-col rounded-md border border-border bg-surface-base">
        <div className="flex items-center gap-1 border-b border-border px-2 py-1.5">
          <Button
            variant="ghost"
            size="sm"
            aria-label="Up one directory"
            disabled={path.length === 0}
            onClick={() => {
              setPath(parentPath(path));
              setSelectedFile(undefined);
            }}
          >
            ..
          </Button>
          <div className="flex min-w-0 flex-1 items-center gap-0.5 overflow-hidden text-[10px] text-text-muted">
            <button
              type="button"
              className="shrink-0 hover:text-text-primary"
              onClick={() => {
                setPath("");
                setSelectedFile(undefined);
              }}
            >
              root
            </button>
            {parts.map((part, index) => (
              <span key={`${part}-${index}`} className="flex min-w-0 items-center">
                <ChevronRight className="size-3 shrink-0" />
                <button
                  type="button"
                  className="truncate hover:text-text-primary"
                  onClick={() => {
                    setPath(parts.slice(0, index + 1).join("/"));
                    setSelectedFile(undefined);
                  }}
                >
                  {part}
                </button>
              </span>
            ))}
          </div>
          <Button
            variant="ghost"
            size="sm"
            aria-label="Refresh directory"
            onClick={() => void directory.refetch()}
          >
            <RefreshCw className="size-3" />
          </Button>
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-1">
          {directory.isPending ? (
            <p className="px-2 py-2 text-[10px] text-text-muted">Loading…</p>
          ) : null}
          {directory.isError ? (
            <p className="px-2 py-2 text-[10px] text-status-failed">
              {describeConnectError(directory.error)}
            </p>
          ) : null}
          {!directory.isPending && !directory.isError && entries.length === 0 ? (
            <p className="px-2 py-2 text-[10px] text-text-muted">Empty directory</p>
          ) : null}
          <ul>
            {entries.map((entry) => (
              <li key={entry.name}>
                <button
                  type="button"
                  className={cn(
                    "flex w-full items-center gap-1.5 rounded-sm px-2 py-1 text-left text-[10px] hover:bg-surface-overlay",
                    selectedFile === joinPath(path, entry.name)
                      ? "bg-surface-overlay text-text-primary"
                      : "text-text-secondary",
                  )}
                  onClick={() => {
                    const entryPath = joinPath(path, entry.name);
                    if (entry.isDir) {
                      setPath(entryPath);
                      setSelectedFile(undefined);
                    } else {
                      setSelectedFile(entryPath);
                    }
                  }}
                >
                  {entry.isDir ? (
                    <Folder className="size-3 text-accent" />
                  ) : (
                    <File className="size-3 text-text-muted" />
                  )}
                  <span className="truncate">{entry.name}</span>
                </button>
              </li>
            ))}
          </ul>
        </div>
      </div>

      <div className="flex min-h-0 flex-col rounded-md border border-border bg-surface-base">
        <div className="flex items-center justify-between gap-2 border-b border-border px-2 py-1.5">
          <span className="truncate font-mono text-[10px] text-text-secondary">
            {selectedFile ?? "Select a file"}
          </span>
          {file.data?.truncated ? <Badge tone="warning">Truncated</Badge> : null}
        </div>
        <div className="min-h-0 flex-1 overflow-auto p-2">
          {selectedFile === undefined ? (
            <p className="text-[10px] text-text-muted">Read-only file browser</p>
          ) : null}
          {file.isPending && selectedFile !== undefined ? (
            <p className="text-[10px] text-text-muted">Loading file…</p>
          ) : null}
          {file.isError ? (
            <p className="text-[10px] text-status-failed">{describeConnectError(file.error)}</p>
          ) : null}
          {file.data?.isBinary ? (
            <p className="text-[10px] text-status-waiting-ask">Binary file preview unavailable.</p>
          ) : null}
          {file.data?.truncated ? (
            <p className="mb-2 text-[10px] text-status-waiting-ask">
              File exceeds the 1 MiB preview limit.
            </p>
          ) : null}
          {!file.data?.isBinary && content.length > 0 ? (
            <pre className="whitespace-pre-wrap font-mono text-[10px] leading-relaxed text-text-secondary">
              {content}
            </pre>
          ) : null}
        </div>
      </div>
    </div>
  );
}

function DiffViewer({ sessionId }: { readonly sessionId: string }) {
  const [staged, setStaged] = useState(false);
  const diffQuery = useGitDiff(sessionId, staged);
  const files = useMemo(
    () => parseUnifiedDiff(diffQuery.data?.unifiedDiff ?? ""),
    [diffQuery.data?.unifiedDiff],
  );

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-2">
      <div className="flex items-center justify-between gap-2">
        <div className="flex items-center gap-1">
          <Button
            variant={staged ? "ghost" : "secondary"}
            size="sm"
            onClick={() => setStaged(false)}
          >
            Unstaged
          </Button>
          <Button
            variant={staged ? "secondary" : "ghost"}
            size="sm"
            onClick={() => setStaged(true)}
          >
            Staged
          </Button>
        </div>
        <div className="flex items-center gap-2 text-[10px] text-text-muted">
          <span>{diffQuery.data?.filesChanged ?? 0} files</span>
          <span className="text-diff-added">+{diffQuery.data?.insertions ?? 0}</span>
          <span className="text-diff-removed">-{diffQuery.data?.deletions ?? 0}</span>
        </div>
      </div>
      <div className="min-h-0 flex-1 overflow-auto rounded-md border border-border bg-surface-base">
        {diffQuery.isPending ? (
          <p className="p-3 text-[10px] text-text-muted">Loading diff…</p>
        ) : null}
        {diffQuery.isError ? (
          <p className="p-3 text-[10px] text-status-failed">
            {describeConnectError(diffQuery.error)}
          </p>
        ) : null}
        {!diffQuery.isPending && !diffQuery.isError && files.length === 0 ? (
          <div className="p-3">
            <EmptyState title="No changes" description="The working tree is clean." />
          </div>
        ) : null}
        {files.map((file) => (
          <section key={file.path} className="border-b border-border last:border-b-0">
            <header className="sticky top-0 z-10 flex items-center gap-2 border-b border-border bg-surface-overlay px-2 py-1">
              <span className="truncate font-mono text-[10px] text-text-primary">{file.path}</span>
            </header>
            <div className="overflow-x-auto font-mono text-[10px] leading-relaxed">
              {file.hunks.map((hunk) => (
                <div key={`${file.path}-${hunk.oldStart}-${hunk.newStart}`}>
                  <div className="bg-surface-overlay px-2 py-0.5 text-accent">{hunk.header}</div>
                  {hunk.lines.map((line, index) => (
                    <div
                      key={`${hunk.oldStart}-${hunk.newStart}-${index}`}
                      className={cn(
                        "flex min-w-max gap-3 px-2",
                        line.kind === "added" && "bg-diff-added-bg text-diff-added",
                        line.kind === "removed" && "bg-diff-removed-bg text-diff-removed",
                        line.kind === "context" && "text-text-secondary",
                        line.kind === "meta" && "italic text-text-muted",
                      )}
                    >
                      <span className="w-8 shrink-0 select-none text-right text-text-muted">
                        {line.oldLine ?? ""}
                      </span>
                      <span className="w-8 shrink-0 select-none text-right text-text-muted">
                        {line.newLine ?? ""}
                      </span>
                      <span className="whitespace-pre">
                        {line.kind === "added" ? "+" : line.kind === "removed" ? "-" : " "}
                        {line.text}
                      </span>
                    </div>
                  ))}
                </div>
              ))}
            </div>
          </section>
        ))}
      </div>
    </div>
  );
}

function PrStatusBadge({ status }: { readonly status: GetPrStatusResponse }) {
  return (
    <a
      href={status.url}
      target="_blank"
      rel="noopener noreferrer"
      className="inline-flex items-center gap-1 rounded-md border border-border bg-surface-base px-2 py-1 font-mono text-[10px] text-text-secondary transition-colors hover:border-accent hover:text-text-primary focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring"
      title={status.title || formatPrBadge(status)}
    >
      <span className="font-semibold text-text-primary">#{status.prNumber}</span>
      <Badge tone={prStateTone(status.state)}>{prStateLabel(status.state)}</Badge>
      <Badge tone={prCiTone(status.ciStatus)}>{prCiLabel(status.ciStatus)}</Badge>
      <ExternalLink className="size-3 text-text-muted" aria-hidden="true" />
      <span className="sr-only">Open pull request in a new tab</span>
    </a>
  );
}

export function WorkspaceInspectorPanel({ session }: { readonly session: Session }) {
  const pr = usePrStatus(session.sessionId);

  return (
    <div className="flex h-full min-h-0 flex-col p-2">
      <Tabs defaultValue="files" className="flex min-h-0 flex-1 flex-col">
        <div className="flex flex-wrap items-center gap-2">
          <TabsList className="self-start">
            <TabsTrigger value="files">Files</TabsTrigger>
            <TabsTrigger value="diff">Git Diff</TabsTrigger>
          </TabsList>
          {pr.data?.hasPr ? <PrStatusBadge status={pr.data} /> : null}
        </div>
        <TabsContent value="files" className="flex min-h-0 flex-1 flex-col">
          <FileBrowser sessionId={session.sessionId} />
        </TabsContent>
        <TabsContent value="diff" className="flex min-h-0 flex-1 flex-col">
          <DiffViewer sessionId={session.sessionId} />
        </TabsContent>
      </Tabs>
    </div>
  );
}
