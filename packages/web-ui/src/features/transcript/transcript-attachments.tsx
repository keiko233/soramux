// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Attachment } from "@soramux/proto-ts";
import FileText from "~icons/solar/document-text-linear";
import ImageIcon from "~icons/solar/gallery-linear";
import { useState } from "react";
import { useAttachment, useAttachmentObjectUrl } from "../../api/attachments";
import { cn } from "../../components/ui/cn";
import { m } from "../../paraglide/messages.js";
import {
  formatFileSize,
  parsePromptSegments,
  type PromptSegment,
} from "../composer/attachment-ref";
import {
  AttachmentPreviewDialog,
  type AttachmentPreview,
} from "../composer/attachment-preview-dialog";
import type { TranscriptAttachment } from "./fold";

function attachmentPreview(link: TranscriptAttachment): AttachmentPreview {
  if (link.kind === "workspace") {
    return {
      kind: "workspace",
      attachmentId: link.id,
      name: link.name,
      path: link.id,
    };
  }
  return {
    kind: "attachment",
    attachmentId: link.id,
    name: link.name,
    ...(link.mimeType === undefined ? {} : { mimeType: link.mimeType }),
    ...(link.sizeBytes === undefined ? {} : { sizeBytes: link.sizeBytes }),
  };
}

function linkPreview(
  link: TranscriptAttachment,
  attachment: Attachment | undefined,
): AttachmentPreview {
  if (attachment === undefined) {
    return attachmentPreview(link);
  }
  return {
    kind: "attachment",
    attachmentId: attachment.attachmentId,
    name: attachment.name,
    mimeType: attachment.mimeType,
    sizeBytes: Number(attachment.sizeBytes),
    isImage: attachment.isImage,
  };
}

function AttachmentTile({
  link,
  onOpen,
}: {
  readonly link: TranscriptAttachment;
  readonly onOpen: (preview: AttachmentPreview) => void;
}) {
  const query = useAttachment(link.kind === "attachment" ? link.id : undefined);
  const attachment = query.data?.attachment;
  const preview = linkPreview(link, attachment);
  const image = attachment?.isImage ?? link.mimeType?.startsWith("image/") ?? false;
  const objectUrl = useAttachmentObjectUrl(image ? link.id : undefined);
  const size = preview.sizeBytes;
  if (link.kind === "workspace") {
    return (
      <button
        type="button"
        onClick={() => onOpen(preview)}
        className="flex max-w-56 items-center gap-2 rounded-lg border border-border bg-card px-2 py-1.5 text-left transition-colors hover:bg-muted"
        title={link.name}
      >
        <FileText className="size-4 shrink-0 text-muted-foreground" />
        <span className="min-w-0">
          <span className="block truncate text-xs text-foreground">{link.name}</span>
          <span className="block truncate text-[10px] text-muted-foreground">{link.id}</span>
        </span>
      </button>
    );
  }
  return (
    <button
      type="button"
      onClick={() => onOpen(preview)}
      className={cn(
        "group flex max-w-44 items-center gap-2 rounded-lg border border-border bg-card p-1.5 text-left transition-colors hover:bg-muted",
      )}
      title={link.name}
    >
      {image && objectUrl.url !== undefined ? (
        <img src={objectUrl.url} alt="" className="size-10 shrink-0 rounded-md object-cover" />
      ) : (
        <span className="flex size-10 shrink-0 items-center justify-center rounded-md bg-muted">
          {image ? (
            <ImageIcon className="size-4 text-muted-foreground" />
          ) : (
            <FileText className="size-4 text-muted-foreground" />
          )}
        </span>
      )}
      <span className="min-w-0">
        <span className="block truncate text-xs text-foreground">{link.name}</span>
        <span className="block truncate text-[10px] text-muted-foreground">
          {size === undefined ? m.attachment_unknown_type() : formatFileSize(size)}
        </span>
      </span>
    </button>
  );
}

export function TranscriptAttachmentStrip({
  attachments,
}: {
  readonly attachments: readonly TranscriptAttachment[];
}) {
  const [preview, setPreview] = useState<AttachmentPreview | undefined>(undefined);
  if (attachments.length === 0) {
    return null;
  }
  return (
    <>
      <div className="flex flex-wrap justify-end gap-1.5">
        {attachments.map((link) => (
          <AttachmentTile
            key={`${link.kind}:${link.id}:${link.name}`}
            link={link}
            onOpen={setPreview}
          />
        ))}
      </div>
      <AttachmentPreviewDialog
        preview={preview}
        open={preview !== undefined}
        onOpenChange={(open) => {
          if (!open) {
            setPreview(undefined);
          }
        }}
      />
    </>
  );
}

function InlineAttachmentPill({
  segment,
  onOpen,
}: {
  readonly segment: Extract<PromptSegment, { kind: "image" | "file" }>;
  readonly onOpen: (preview: AttachmentPreview) => void;
}) {
  const query = useAttachment(segment.refId);
  const attachment = query.data?.attachment;
  const isImage = attachment?.isImage ?? segment.kind === "image";
  const objectUrl = useAttachmentObjectUrl(isImage ? segment.refId : undefined);
  const preview: AttachmentPreview = {
    attachmentId: segment.refId,
    name: attachment?.name ?? segment.name,
    ...(attachment === undefined
      ? { isImage: segment.kind === "image" }
      : { mimeType: attachment.mimeType, sizeBytes: Number(attachment.sizeBytes), isImage }),
  };
  return (
    <button
      type="button"
      onClick={() => onOpen(preview)}
      className="mx-0.5 inline-flex h-5 max-w-full translate-y-px items-center gap-1 rounded border border-border bg-muted px-1.5 align-middle font-mono text-[11px] text-foreground hover:bg-card"
    >
      {isImage && objectUrl.url !== undefined ? (
        <img src={objectUrl.url} alt="" className="size-4 shrink-0 rounded-[3px] object-cover" />
      ) : isImage ? (
        <ImageIcon className="size-3.5 shrink-0 text-muted-foreground" />
      ) : (
        <FileText className="size-3.5 shrink-0 text-muted-foreground" />
      )}
      <span className="max-w-44 truncate">{segment.name}</span>
      {preview.sizeBytes === undefined ? null : (
        <span className="text-muted-foreground">{formatFileSize(preview.sizeBytes)}</span>
      )}
    </button>
  );
}

/** Renders user prompt text with inline attachment pills and a single shared preview dialog. */
export function UserPromptText({ text }: { readonly text: string }) {
  const [preview, setPreview] = useState<AttachmentPreview | undefined>(undefined);
  const segments = parsePromptSegments(text);
  return (
    <>
      {segments.map((segment, index) => {
        if (segment.kind === "text") {
          return <span key={index}>{segment.text}</span>;
        }
        if (segment.kind === "workspace") {
          return (
            <button
              key={index}
              type="button"
              onClick={() =>
                setPreview({
                  kind: "workspace",
                  attachmentId: segment.path,
                  name: segment.name,
                  mimeType: m.attachment_workspace_file(),
                  path: segment.path,
                })
              }
              className="mx-0.5 inline-flex h-5 max-w-full translate-y-px items-center gap-1 rounded border border-border bg-muted px-1.5 align-middle font-mono text-[11px] text-foreground hover:bg-card"
            >
              <FileText className="size-3.5 shrink-0 text-muted-foreground" />
              <span className="max-w-52 truncate">{segment.path}</span>
            </button>
          );
        }
        return <InlineAttachmentPill key={index} segment={segment} onOpen={setPreview} />;
      })}
      <AttachmentPreviewDialog
        preview={preview}
        open={preview !== undefined}
        onOpenChange={(open) => {
          if (!open) {
            setPreview(undefined);
          }
        }}
      />
    </>
  );
}
