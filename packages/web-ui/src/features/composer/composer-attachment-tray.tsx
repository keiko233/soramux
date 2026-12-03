// SPDX-License-Identifier: AGPL-3.0-or-later

import AlertCircle from "~icons/solar/danger-circle-linear";
import FileText from "~icons/solar/document-text-linear";
import ImageIcon from "~icons/solar/gallery-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Plus from "~icons/solar/add-linear";
import X from "~icons/solar/close-linear";
import { useAttachmentObjectUrl } from "../../api/attachments";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import { formatFileSize } from "./attachment-ref";

export interface DraftAttachment {
  readonly attachmentId: string;
  readonly name: string;
  readonly mimeType: string;
  readonly sizeBytes: number;
  readonly isImage: boolean;
  readonly status: "uploading" | "ready" | "error";
  readonly error?: string;
  readonly localUrl?: string;
}

function Thumbnail({ attachment }: { readonly attachment: DraftAttachment }) {
  const remote = useAttachmentObjectUrl(
    attachment.status === "ready" && attachment.localUrl === undefined
      ? attachment.attachmentId
      : undefined,
  );
  const source = attachment.localUrl ?? remote.url;
  if (!attachment.isImage) {
    return (
      <span className="flex size-9 shrink-0 items-center justify-center rounded-md bg-muted">
        <FileText className="size-4 text-muted-foreground" />
      </span>
    );
  }
  return (
    <span className="flex size-9 shrink-0 items-center justify-center overflow-hidden rounded-md bg-muted">
      {source === undefined ? (
        <ImageIcon className="size-4 text-muted-foreground" />
      ) : (
        <img src={source} alt="" className="size-full object-cover" />
      )}
    </span>
  );
}

export function ComposerAttachmentTray({
  attachments,
  onPreview,
  onInsertRef,
  onRemove,
  disabled = false,
}: {
  readonly attachments: readonly DraftAttachment[];
  readonly onPreview: (attachment: DraftAttachment) => void;
  readonly onInsertRef: (attachment: DraftAttachment) => void;
  readonly onRemove: (attachment: DraftAttachment) => void;
  readonly disabled?: boolean;
}) {
  if (attachments.length === 0) {
    return null;
  }
  return (
    <div
      className="flex flex-wrap gap-1.5 border-b border-border px-2.5 py-2"
      aria-label={m.composer_attachment_tray()}
    >
      {attachments.map((attachment) => (
        <div
          key={attachment.attachmentId}
          className={cn(
            "group flex max-w-full items-center gap-2 rounded-lg border bg-card py-1 pr-1 pl-1.5",
            attachment.status === "error" ? "border-destructive/40" : "border-border",
          )}
        >
          <button
            type="button"
            className="flex min-w-0 items-center gap-2 text-left disabled:cursor-default"
            disabled={attachment.status !== "ready"}
            onClick={() => onPreview(attachment)}
            aria-label={m.composer_preview_attachment({ name: attachment.name })}
          >
            <Thumbnail attachment={attachment} />
            <span className="min-w-0">
              <span className="block max-w-44 truncate text-xs text-foreground">
                {attachment.name}
              </span>
              <span className="flex items-center gap-1 text-[10px] text-muted-foreground">
                {attachment.status === "uploading" ? (
                  <>
                    <Loader2 className="size-3.5 animate-spin" />
                    {m.composer_attachment_uploading()}
                  </>
                ) : attachment.status === "error" ? (
                  <>
                    <AlertCircle className="size-3.5 text-destructive" />
                    <span className="text-destructive">
                      {attachment.error ?? m.composer_attachment_upload_failed()}
                    </span>
                  </>
                ) : (
                  formatFileSize(attachment.sizeBytes)
                )}
              </span>
            </span>
          </button>
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            className="text-muted-foreground opacity-70 group-hover:opacity-100"
            aria-label={m.composer_insert_attachment_ref({ name: attachment.name })}
            title={m.composer_insert_attachment_ref({ name: attachment.name })}
            disabled={disabled || attachment.status !== "ready"}
            onClick={() => onInsertRef(attachment)}
          >
            <Plus className="size-3.5" />
          </Button>
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            className="text-muted-foreground opacity-70 group-hover:opacity-100"
            aria-label={m.composer_remove_attachment({ name: attachment.name })}
            title={m.composer_remove_attachment({ name: attachment.name })}
            disabled={disabled}
            onClick={() => onRemove(attachment)}
          >
            <X className="size-3.5" />
          </Button>
        </div>
      ))}
    </div>
  );
}
