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
      <span className="flex size-5 shrink-0 items-center justify-center text-tx2">
        <FileText className="size-4" />
      </span>
    );
  }
  return (
    <span className="flex size-5 shrink-0 items-center justify-center overflow-hidden bg-s4">
      {source === undefined ? (
        <ImageIcon className="size-4 text-tx2" />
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
    <div className="flex flex-wrap gap-2 px-3 pt-3" aria-label={m.composer_attachment_tray()}>
      {attachments.map((attachment) => (
        <div
          key={attachment.attachmentId}
          className={cn(
            "group flex h-7 max-w-full items-center gap-2 bg-s3 pr-0.5 pl-2",
            attachment.status === "error" && "shadow-[inset_0_-2px_0_var(--err)]",
          )}
        >
          <button
            type="button"
            className="flex min-w-0 items-center gap-2 text-left text-xs disabled:cursor-default"
            disabled={attachment.status !== "ready"}
            onClick={() => onPreview(attachment)}
            aria-label={m.composer_preview_attachment({ name: attachment.name })}
          >
            <Thumbnail attachment={attachment} />
            <span className="flex min-w-0 items-center gap-2">
              <span className="block max-w-44 truncate text-foreground">{attachment.name}</span>
              <span className="flex shrink-0 items-center gap-1 text-[11px] text-tx3">
                {attachment.status === "uploading" ? (
                  <>
                    <Loader2 className="size-3.5 animate-spin" />
                    {m.composer_attachment_uploading()}
                  </>
                ) : attachment.status === "error" ? (
                  <>
                    <AlertCircle className="size-3.5 text-err" />
                    <span className="text-err">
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
            className="size-[22px] text-tx3 opacity-0 group-hover:opacity-100 focus-visible:opacity-100"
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
            className="size-[22px] text-tx3 opacity-70 hover:text-foreground group-hover:opacity-100"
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
