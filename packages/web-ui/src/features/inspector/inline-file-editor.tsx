// SPDX-License-Identifier: AGPL-3.0-or-later

import { createTwoFilesPatch } from "diff";
import { useCallback, useMemo, useState } from "react";
import DangerCircle from "~icons/solar/danger-circle-linear";
import DisketteIcon from "~icons/solar/diskette-linear";
import EyeIcon from "~icons/solar/eye-linear";
import PenIcon from "~icons/solar/pen-linear";
import RotateIcon from "~icons/solar/rotate-anticlockwise-linear";
import { describeConnectError } from "../../api/errors";
import { useReadFile } from "../../api/workspace";
import { isOptimisticLockAborted, useWriteFile } from "../../api/workspace-git";
import { Button } from "../../components/ui/button";
import { m } from "../../paraglide/messages.js";
import { DiffCode } from "./diff-view";
import { parseDiffRows, splitPathParts, type DiffRow } from "./git-diff-parser";

const MAX_EDITABLE_BYTES = 4 * 1024 * 1024;

interface EditSessionState {
  readonly path: string;
  readonly mode: "preview" | "edit";
  readonly baseText: string;
  readonly baseSha256: string;
  readonly draftText: string;
  readonly conflictDiskText: string | undefined;
  readonly showConflictDiff: boolean;
  readonly statusMessage: string | undefined;
}

export function InlineFileEditor({
  sessionId,
  path,
  languageLabel,
}: {
  readonly sessionId: string;
  readonly path: string;
  readonly languageLabel: string;
}) {
  const file = useReadFile(sessionId, path, { maxBytes: MAX_EDITABLE_BYTES, enabled: true });
  const writeFile = useWriteFile();
  const [editSession, setEditSession] = useState<EditSessionState | undefined>(undefined);

  const decodedDisk = useMemo(() => {
    if (file.data === undefined || file.data.isBinary) {
      return undefined;
    }
    return new TextDecoder().decode(file.data.content);
  }, [file.data]);

  const activeSession = editSession?.path === path ? editSession : undefined;
  const mode = activeSession?.mode ?? "preview";
  const hasUnsavedSessionChanges =
    activeSession !== undefined &&
    (activeSession.draftText !== activeSession.baseText ||
      activeSession.conflictDiskText !== undefined);

  const baseText = hasUnsavedSessionChanges ? activeSession.baseText : (decodedDisk ?? "");
  const baseSha256 = hasUnsavedSessionChanges
    ? activeSession.baseSha256
    : (file.data?.sha256 ?? "");
  const draftText = hasUnsavedSessionChanges ? activeSession.draftText : (decodedDisk ?? "");
  const conflictDiskText = activeSession?.conflictDiskText;
  const showConflictDiff = activeSession?.showConflictDiff ?? false;
  const statusMessage = activeSession?.statusMessage;

  const isDirty = mode === "edit" && draftText !== baseText;
  const canEdit =
    file.data !== undefined &&
    !file.data.isBinary &&
    !file.data.truncated &&
    file.data.sha256.length > 0;

  const updateSession = useCallback(
    (patch: Partial<Omit<EditSessionState, "path">>) => {
      setEditSession((prev) => {
        const current: EditSessionState =
          prev?.path === path
            ? prev
            : {
                path,
                mode: "preview",
                baseText: decodedDisk ?? "",
                baseSha256: file.data?.sha256 ?? "",
                draftText: decodedDisk ?? "",
                conflictDiskText: undefined,
                showConflictDiff: false,
                statusMessage: undefined,
              };
        return { ...current, ...patch };
      });
    },
    [decodedDisk, file.data?.sha256, path],
  );

  const performSave = useCallback(
    (expectedSha: string) => {
      if (!canEdit) {
        return;
      }
      const encoded = new TextEncoder().encode(draftText);
      writeFile.mutate(
        {
          sessionId,
          relativePath: path,
          content: encoded,
          expectedSha256: expectedSha,
          createOnly: false,
        },
        {
          onSuccess: (res) => {
            updateSession({
              baseText: draftText,
              baseSha256: res.sha256,
              draftText,
              conflictDiskText: undefined,
              showConflictDiff: false,
              statusMessage: m.spec01_editor_saved(),
            });
          },
          onError: async (err) => {
            if (isOptimisticLockAborted(err)) {
              const refreshed = await file.refetch();
              const latestBytes = refreshed.data?.content;
              const latestText =
                latestBytes === undefined ? baseText : new TextDecoder().decode(latestBytes);
              updateSession({
                baseText,
                baseSha256,
                draftText,
                conflictDiskText: latestText,
                statusMessage: undefined,
              });
              return;
            }
            updateSession({ statusMessage: describeConnectError(err) });
          },
        },
      );
    },
    [baseSha256, baseText, canEdit, draftText, file, path, sessionId, updateSession, writeFile],
  );

  const handleReloadFromDisk = async () => {
    const refreshed = await file.refetch();
    if (refreshed.data !== undefined && !refreshed.data.isBinary) {
      const latest = new TextDecoder().decode(refreshed.data.content);
      updateSession({
        baseText: latest,
        baseSha256: refreshed.data.sha256,
        draftText: latest,
        conflictDiskText: undefined,
        showConflictDiff: false,
        statusMessage: undefined,
      });
      return;
    }
    updateSession({
      conflictDiskText: undefined,
      showConflictDiff: false,
      statusMessage: undefined,
    });
  };

  const handleOverwriteDisk = async () => {
    const refreshed = await file.refetch();
    const latestSha = refreshed.data?.sha256 ?? baseSha256;
    if (latestSha.length > 0) {
      performSave(latestSha);
    }
  };

  const preview = useMemo(() => {
    const source = mode === "edit" ? draftText : (decodedDisk ?? "");
    const lines = source.split("\n");
    if (lines.length > 0 && lines[lines.length - 1] === "") {
      lines.pop();
    }
    const rows: readonly DiffRow[] = lines.map((line, index) => ({
      kind: "context" as const,
      number: index + 1,
      text: line,
    }));
    return { lines, rows };
  }, [decodedDisk, draftText, mode]);

  const conflictRows = useMemo<readonly DiffRow[]>(() => {
    if (conflictDiskText === undefined || !showConflictDiff) {
      return [];
    }
    const patch = createTwoFilesPatch(
      `disk/${path}`,
      `draft/${path}`,
      conflictDiskText,
      draftText,
      "disk",
      "draft",
      { context: 3 },
    );
    const bodyStart = patch.indexOf("@@");
    return bodyStart === -1 ? [] : parseDiffRows(patch.slice(bodyStart));
  }, [conflictDiskText, draftText, path, showConflictDiff]);

  const parts = splitPathParts(path);
  const lineCount = mode === "edit" ? draftText.split("\n").length : preview.lines.length;
  const lineLabel =
    lineCount === 1
      ? m.inspector_file_lines_one({ count: lineCount })
      : m.inspector_file_lines_other({ count: lineCount });

  let body;
  if (file.isPending) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-xs text-tx3">
        {m.inspector_loading_file_preview()}
      </div>
    );
  } else if (file.isError) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-xs text-destructive">
        {describeConnectError(file.error)}
      </div>
    );
  } else if (file.data?.isBinary) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-xs text-tx3">
        {m.inspector_binary_preview()}
      </div>
    );
  } else if (mode === "edit") {
    const gutterCount = Math.max(1, draftText.split("\n").length);
    body = (
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-background">
        {conflictDiskText !== undefined ? (
          <div className="flex shrink-0 flex-col gap-2 border-b border-background bg-warn/15 px-3.5 py-2 text-xs">
            <div className="flex items-center gap-2 text-warning">
              <DangerCircle className="size-4 shrink-0" />
              <span className="min-w-0 flex-1 font-medium">{m.spec01_editor_conflict_title()}</span>
            </div>
            <div className="flex flex-wrap items-center gap-1.5">
              <Button
                type="button"
                variant="outline"
                size="sm"
                className="h-6 text-xs"
                onClick={() => void handleReloadFromDisk()}
              >
                <RotateIcon className="size-3" />
                {m.spec01_editor_reload()}
              </Button>
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 text-xs"
                onClick={() => updateSession({ showConflictDiff: !showConflictDiff })}
              >
                {m.spec01_editor_show_diff()}
              </Button>
              <Button
                type="button"
                variant="primary"
                size="sm"
                className="h-6 text-xs"
                disabled={writeFile.isPending}
                onClick={() => void handleOverwriteDisk()}
              >
                {m.spec01_editor_overwrite()}
              </Button>
            </div>
            {showConflictDiff && conflictRows.length > 0 ? (
              <div className="max-h-40 overflow-auto border border-background bg-s1">
                <DiffCode rows={conflictRows} />
              </div>
            ) : null}
          </div>
        ) : null}

        <div className="flex min-h-0 flex-1 overflow-auto font-mono text-xs leading-5">
          <div
            aria-hidden="true"
            className="w-10 shrink-0 bg-s1 py-2 pr-3 text-right text-tx3 tabular-nums select-none"
          >
            {Array.from({ length: gutterCount }, (_, index) => (
              <div key={index + 1}>{index + 1}</div>
            ))}
          </div>
          <textarea
            value={draftText}
            spellCheck={false}
            onChange={(event) => {
              updateSession({
                baseText,
                baseSha256,
                draftText: event.target.value,
                statusMessage: undefined,
              });
            }}
            onKeyDown={(event) => {
              if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "s") {
                event.preventDefault();
                if (isDirty && !writeFile.isPending) {
                  performSave(baseSha256);
                }
              } else if (event.key === "Tab") {
                event.preventDefault();
                const target = event.currentTarget;
                const start = target.selectionStart;
                const end = target.selectionEnd;
                const next = `${draftText.slice(0, start)}  ${draftText.slice(end)}`;
                updateSession({
                  baseText,
                  baseSha256,
                  draftText: next,
                  statusMessage: undefined,
                });
                requestAnimationFrame(() => {
                  target.selectionStart = start + 2;
                  target.selectionEnd = start + 2;
                });
              }
            }}
            className="min-h-full w-full flex-1 resize-none bg-background px-3 py-2 font-mono text-xs leading-5 text-foreground focus:outline-none"
          />
        </div>
      </div>
    );
  } else if (preview.rows.length === 0) {
    body = (
      <div className="flex flex-1 items-center justify-center p-6 text-xs text-tx3">
        {m.inspector_empty_file()}
      </div>
    );
  } else {
    body = (
      <div className="min-h-0 flex-1 overflow-auto bg-background py-1.5">
        <DiffCode rows={preview.rows} className="bg-background" />
        {file.data?.truncated ? (
          <p className="px-3.5 py-2.5 text-[11px] text-tx3">{m.inspector_preview_truncated()}</p>
        ) : null}
      </div>
    );
  }

  return (
    <div className="flex min-h-0 w-full flex-1 flex-col overflow-hidden">
      <div className="flex shrink-0 items-center gap-2 px-3.5 py-2">
        <span className="min-w-0 flex-1 truncate font-mono text-xs text-foreground" title={path}>
          {parts.name}
        </span>
        {isDirty ? (
          <span className="inline-flex h-5 shrink-0 items-center bg-warn/20 px-1.5 text-[11px] font-medium text-warning">
            {m.spec01_editor_dirty()}
          </span>
        ) : statusMessage !== undefined ? (
          <span className="truncate text-[11px] text-tx3">{statusMessage}</span>
        ) : null}
        {file.data !== undefined && !file.data.isBinary ? (
          <span className="inline-flex h-5 shrink-0 items-center bg-s3 px-1 text-[11px] leading-none text-tx2">
            {languageLabel} · {lineLabel}
          </span>
        ) : null}
        {canEdit ? (
          mode === "preview" ? (
            <Button
              type="button"
              variant="ghost"
              size="sm"
              className="h-6 px-2 text-xs"
              onClick={() =>
                updateSession({
                  mode: "edit",
                  baseText,
                  baseSha256,
                  draftText,
                })
              }
            >
              <PenIcon className="size-3" />
              {m.spec01_editor_edit()}
            </Button>
          ) : (
            <div className="flex shrink-0 items-center gap-1">
              <Button
                type="button"
                variant="ghost"
                size="sm"
                className="h-6 px-2 text-xs"
                onClick={() => updateSession({ mode: "preview" })}
              >
                <EyeIcon className="size-3" />
                {m.spec01_editor_preview()}
              </Button>
              <Button
                type="button"
                variant="primary"
                size="sm"
                className="h-6 px-2 text-xs"
                disabled={!isDirty || writeFile.isPending}
                onClick={() => performSave(baseSha256)}
              >
                <DisketteIcon className="size-3" />
                {m.spec01_editor_save()}
              </Button>
            </div>
          )
        ) : null}
      </div>
      {body}
    </div>
  );
}
