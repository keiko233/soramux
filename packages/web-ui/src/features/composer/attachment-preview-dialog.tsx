// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Attachment } from "@soramux/proto-ts";
import Download from "~icons/solar/download-minimalistic-linear";
import FileText from "~icons/solar/document-text-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import { useAttachment, useAttachmentObjectUrl } from "../../api/attachments";
import { describeConnectError } from "../../api/errors";
import { Button } from "../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../components/ui/dialog";
import { m } from "../../paraglide/messages.js";
import { formatFileSize } from "./attachment-ref";

export interface AttachmentPreview {
  readonly kind?: "attachment" | "workspace";
  readonly attachmentId: string;
  readonly name: string;
  readonly mimeType?: string;
  readonly sizeBytes?: number;
  readonly isImage?: boolean;
  /** Workspace-relative path for `kind === "workspace"` previews. */
  readonly path?: string;
}

function previewFromAttachment(attachment: Attachment): AttachmentPreview {
  return {
    kind: "attachment",
    attachmentId: attachment.attachmentId,
    name: attachment.name,
    mimeType: attachment.mimeType,
    sizeBytes: Number(attachment.sizeBytes),
    isImage: attachment.isImage,
  };
}

function FileMetadata({
  preview,
  data,
}: {
  readonly preview: AttachmentPreview;
  readonly data: Uint8Array | undefined;
}) {
  return (
    <div className="flex items-center gap-3 rounded-lg border border-border bg-card p-3">
      <span className="flex size-10 shrink-0 items-center justify-center rounded-lg bg-muted">
        <FileText className="size-5 text-muted-foreground" />
      </span>
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-medium text-foreground">{preview.name}</p>
        <p className="text-xs text-muted-foreground">
          {preview.kind === "workspace"
            ? m.attachment_workspace_file()
            : (preview.mimeType ?? m.attachment_unknown_type())}
          {preview.sizeBytes === undefined ? "" : ` · ${formatFileSize(preview.sizeBytes)}`}
        </p>
        {preview.kind === "workspace" && preview.path !== undefined ? (
          <p className="mt-1 truncate font-mono text-[10px] text-muted-foreground/70">
            {preview.path}
          </p>
        ) : null}
        {data === undefined ? null : (
          <p className="mt-1 truncate font-mono text-[10px] text-muted-foreground/70">
            {preview.attachmentId}
          </p>
        )}
      </div>
    </div>
  );
}

function PreviewBody({
  preview,
  data,
  error,
}: {
  readonly preview: AttachmentPreview;
  readonly data: Uint8Array | undefined;
  readonly error: Error | undefined;
}) {
  const objectUrl = useAttachmentObjectUrl(preview.isImage ? preview.attachmentId : undefined);
  if (error !== undefined) {
    return (
      <p
        role="alert"
        className="rounded-lg border border-destructive/30 bg-destructive/10 p-3 text-xs text-destructive"
      >
        {describeConnectError(error)}
      </p>
    );
  }
  if (preview.kind === "workspace" || preview.isImage !== true) {
    return <FileMetadata preview={preview} data={data} />;
  }
  if (objectUrl.url === undefined) {
    return (
      <div className="flex h-48 items-center justify-center rounded-lg border border-border bg-card text-xs text-muted-foreground">
        <Loader2 className="mr-2 size-4 animate-spin" />
        {m.attachment_loading_preview()}
      </div>
    );
  }
  return (
    <div className="flex max-h-[65vh] items-center justify-center overflow-hidden rounded-lg border border-border bg-black/30">
      <img
        src={objectUrl.url}
        alt={preview.name}
        className="max-h-[65vh] w-auto max-w-full object-contain"
      />
    </div>
  );
}

/**
 * Radix Dialog lightbox for one uploaded attachment. Image payloads are streamed through
 * `GetAttachment` into a cached object URL; other files show metadata and a download action.
 */
export function AttachmentPreviewDialog({
  preview,
  open,
  onOpenChange,
}: {
  readonly preview: AttachmentPreview | undefined;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const attachmentId = preview?.attachmentId;
  const isWorkspace = preview?.kind === "workspace";
  const query = useAttachment(open && !isWorkspace ? attachmentId : undefined);
  const resolved =
    query.data?.attachment === undefined ? preview : previewFromAttachment(query.data.attachment);
  const data = query.data?.data;
  const download = () => {
    if (data === undefined || resolved === undefined || isWorkspace) {
      return;
    }
    const blob = new Blob([new Uint8Array(data)], {
      type: resolved.mimeType ?? "application/octet-stream",
    });
    const url = URL.createObjectURL(blob);
    const anchor = document.createElement("a");
    anchor.href = url;
    anchor.download = resolved.name;
    anchor.click();
    URL.revokeObjectURL(url);
  };
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      {resolved === undefined ? null : (
        <DialogContent className="max-w-2xl gap-3 p-4">
          <DialogHeader>
            <DialogTitle className="truncate">{resolved.name}</DialogTitle>
            <DialogDescription>
              {resolved.kind === "workspace"
                ? m.attachment_workspace_file()
                : (resolved.mimeType ?? m.attachment_unknown_type())}
              {resolved.sizeBytes === undefined ? "" : ` · ${formatFileSize(resolved.sizeBytes)}`}
            </DialogDescription>
          </DialogHeader>
          <PreviewBody preview={resolved} data={data} error={query.error ?? undefined} />
          <DialogFooter>
            <Button
              variant="outline"
              size="sm"
              disabled={data === undefined || isWorkspace}
              onClick={download}
            >
              <Download className="size-4" />
              {m.attachment_download()}
            </Button>
          </DialogFooter>
        </DialogContent>
      )}
    </Dialog>
  );
}
