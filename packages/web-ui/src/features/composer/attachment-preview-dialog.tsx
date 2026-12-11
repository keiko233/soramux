// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Attachment } from "@soramux/proto-ts";
import { useState } from "react";
import Check from "~icons/solar/check-linear";
import CopyIcon from "~icons/solar/copy-linear";
import Download from "~icons/solar/download-minimalistic-linear";
import FileText from "~icons/solar/document-text-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import PenIcon from "~icons/solar/pen-new-square-linear";
import { useAttachment, useAttachmentObjectUrl, useUploadAttachment } from "../../api/attachments";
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
import { ImageMarkupCanvas } from "../preview/image-markup-canvas";
import { formatAttachmentRef, formatFileSize } from "./attachment-ref";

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

function downloadBytes(bytes: Uint8Array, name: string, mimeType: string): void {
  const blob = new Blob([new Uint8Array(bytes)], { type: mimeType });
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = name;
  anchor.click();
  URL.revokeObjectURL(url);
}

function FileMetadata({
  preview,
  data,
}: {
  readonly preview: AttachmentPreview;
  readonly data: Uint8Array | undefined;
}) {
  return (
    <div className="flex items-center gap-3 bg-s2 p-3">
      <span className="flex size-10 shrink-0 items-center justify-center bg-s3">
        <FileText className="size-5 text-tx2" />
      </span>
      <div className="min-w-0 flex-1">
        <p className="truncate text-sm font-medium text-foreground">{preview.name}</p>
        <p className="text-xs text-tx3">
          {preview.kind === "workspace"
            ? m.attachment_workspace_file()
            : (preview.mimeType ?? m.attachment_unknown_type())}
          {preview.sizeBytes === undefined ? "" : ` · ${formatFileSize(preview.sizeBytes)}`}
        </p>
        {preview.kind === "workspace" && preview.path !== undefined ? (
          <p className="mt-1 truncate font-mono text-[10px] text-tx3">{preview.path}</p>
        ) : null}
        {data === undefined ? null : (
          <p className="mt-1 truncate font-mono text-[10px] text-tx3">{preview.attachmentId}</p>
        )}
      </div>
    </div>
  );
}

function PreviewBody({
  preview,
  data,
  error,
  annotating,
  isSavingAnnotation,
  onSaveAnnotatedCopy,
}: {
  readonly preview: AttachmentPreview;
  readonly data: Uint8Array | undefined;
  readonly error: Error | undefined;
  readonly annotating: boolean;
  readonly isSavingAnnotation: boolean;
  readonly onSaveAnnotatedCopy: (payload: {
    readonly name: string;
    readonly mimeType: "image/png";
    readonly data: Uint8Array;
  }) => Promise<void>;
}) {
  const objectUrl = useAttachmentObjectUrl(preview.isImage ? preview.attachmentId : undefined);
  if (error !== undefined) {
    return (
      <p role="alert" className="bg-err-soft p-3 text-xs text-err">
        {describeConnectError(error)}
      </p>
    );
  }
  if (preview.kind === "workspace" || preview.isImage !== true) {
    return <FileMetadata preview={preview} data={data} />;
  }
  if (objectUrl.url === undefined) {
    return (
      <div className="flex h-48 items-center justify-center bg-s2 text-xs text-tx3">
        <Loader2 className="mr-2 size-4 animate-spin" />
        {m.attachment_loading_preview()}
      </div>
    );
  }
  if (annotating) {
    return (
      <ImageMarkupCanvas
        imageUrl={objectUrl.url}
        fileName={preview.name}
        isSaving={isSavingAnnotation}
        onSaveAnnotatedCopy={onSaveAnnotatedCopy}
      />
    );
  }
  return (
    <div className="flex max-h-[65vh] items-center justify-center overflow-hidden bg-[#050506]">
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
 * `GetAttachment` into a cached object URL and support non-destructive `<canvas>` markup
 * (`Rectangle`, `Arrow`, `Text` callout, `Undo`, `Save Annotated Copy`); other files show
 * metadata and a download action.
 */
export function AttachmentPreviewDialog({
  preview,
  open,
  onOpenChange,
  onAnnotatedSaved,
}: {
  readonly preview: AttachmentPreview | undefined;
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onAnnotatedSaved?: ((attachment: Attachment) => void) | undefined;
}) {
  const attachmentId = preview?.attachmentId;
  const isWorkspace = preview?.kind === "workspace";
  const query = useAttachment(open && !isWorkspace ? attachmentId : undefined);
  const uploadAttachment = useUploadAttachment();

  const [annotating, setAnnotating] = useState(false);
  const [savedAttachmentRef, setSavedAttachmentRef] = useState<string | undefined>(undefined);
  const [copiedRef, setCopiedRef] = useState(false);

  const resolved =
    query.data?.attachment === undefined ? preview : previewFromAttachment(query.data.attachment);
  const data = query.data?.data;
  const canAnnotate = !isWorkspace && resolved?.isImage === true;

  const handleOpenChange = (nextOpen: boolean) => {
    if (!nextOpen) {
      setAnnotating(false);
      setSavedAttachmentRef(undefined);
      setCopiedRef(false);
    }
    onOpenChange(nextOpen);
  };

  const download = () => {
    if (data === undefined || resolved === undefined || isWorkspace) {
      return;
    }
    downloadBytes(data, resolved.name, resolved.mimeType ?? "application/octet-stream");
  };

  const handleSaveAnnotatedCopy = async (payload: {
    readonly name: string;
    readonly mimeType: "image/png";
    readonly data: Uint8Array;
  }) => {
    try {
      const uploaded = await uploadAttachment.mutateAsync({
        name: payload.name,
        mimeType: payload.mimeType,
        data: payload.data,
      });
      if (uploaded.attachmentId.length > 0) {
        const refToken = formatAttachmentRef({
          attachmentId: uploaded.attachmentId,
          name: uploaded.name,
          isImage: true,
        });
        setSavedAttachmentRef(refToken);
        await globalThis.navigator?.clipboard?.writeText(refToken);
        onAnnotatedSaved?.(uploaded);
        setAnnotating(false);
        return;
      }
    } catch {
      // Fall back to direct browser download if upload fails while offline.
    }
    downloadBytes(payload.data, payload.name, payload.mimeType);
    setAnnotating(false);
  };

  const handleCopySavedRef = async () => {
    if (savedAttachmentRef === undefined) {
      return;
    }
    await globalThis.navigator?.clipboard?.writeText(savedAttachmentRef);
    setCopiedRef(true);
    setTimeout(() => setCopiedRef(false), 1_500);
  };

  return (
    <Dialog open={open} onOpenChange={handleOpenChange}>
      {resolved === undefined ? null : (
        <DialogContent className="max-w-3xl gap-3 p-4">
          <DialogHeader className="px-0 pt-0 pb-0">
            <DialogTitle className="truncate">{resolved.name}</DialogTitle>
            <DialogDescription>
              {resolved.kind === "workspace"
                ? m.attachment_workspace_file()
                : (resolved.mimeType ?? m.attachment_unknown_type())}
              {resolved.sizeBytes === undefined ? "" : ` · ${formatFileSize(resolved.sizeBytes)}`}
            </DialogDescription>
          </DialogHeader>

          <PreviewBody
            preview={resolved}
            data={data}
            error={query.error ?? undefined}
            annotating={annotating}
            isSavingAnnotation={uploadAttachment.isPending}
            onSaveAnnotatedCopy={handleSaveAnnotatedCopy}
          />

          {savedAttachmentRef !== undefined ? (
            <div className="flex items-center justify-between gap-2 bg-s2 px-3 py-2 text-xs">
              <div className="min-w-0 flex-1">
                <p className="font-medium text-foreground">{m.spec03_markup_saved_notice()}</p>
                <p className="mt-0.5 truncate font-mono text-[11px] text-tx2">
                  {savedAttachmentRef}
                </p>
              </div>
              <Button
                type="button"
                variant="secondary"
                size="xs"
                onClick={() => void handleCopySavedRef()}
                className="gap-1"
              >
                {copiedRef ? <Check className="size-3.5" /> : <CopyIcon className="size-3.5" />}
                {copiedRef ? m.spec03_picked_copied() : m.spec03_markup_copy_ref()}
              </Button>
            </div>
          ) : null}

          <DialogFooter className="bg-transparent px-0 py-0">
            {canAnnotate ? (
              <Button
                type="button"
                variant={annotating ? "default" : "secondary"}
                size="sm"
                aria-pressed={annotating}
                onClick={() => setAnnotating((current) => !current)}
              >
                <PenIcon className="size-4" />
                {m.spec03_markup_toggle()}
              </Button>
            ) : null}
            <Button
              variant="secondary"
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
