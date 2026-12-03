// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type Dispatch,
  type SetStateAction,
} from "react";
import { attachmentIdsInText, workspacePathsInText } from "./attachment-ref";
import type { AttachmentPreview } from "./attachment-preview-dialog";
import type { DraftAttachment } from "./composer-attachment-tray";

/**
 * Collects the attachment ids that must accompany a prompt: every inline token plus every
 * ready tray attachment, deduplicated in first-seen order. Tray entries stay authoritative so
 * an attachment is sent even if the user deleted its visible pill.
 */
export function promptAttachmentIds(
  text: string,
  attachments: readonly DraftAttachment[],
): string[] {
  const ids: string[] = [];
  for (const id of attachmentIdsInText(text)) {
    if (!ids.includes(id)) {
      ids.push(id);
    }
  }
  for (const attachment of attachments) {
    if (
      attachment.status === "ready" &&
      attachment.attachmentId.startsWith("att_") &&
      !ids.includes(attachment.attachmentId)
    ) {
      ids.push(attachment.attachmentId);
    }
  }
  return ids;
}

export interface ComposerAttachmentsState {
  readonly attachments: readonly DraftAttachment[];
  readonly preview: AttachmentPreview | undefined;
  readonly setPreview: (preview: AttachmentPreview | undefined) => void;
  readonly setAttachments: Dispatch<SetStateAction<readonly DraftAttachment[]>>;
  readonly removeAttachment: (attachment: DraftAttachment) => void;
  readonly attachmentIdsFor: (text: string) => string[];
  readonly resourcePathsFor: (text: string) => string[];
  readonly canSubmit: boolean;
  readonly reset: () => void;
}

/**
 * Owns draft attachments for one composer, including local preview URL cleanup.
 * Submission derives ids from the visible prompt tokens so tray insert/remove stays authoritative.
 */
export function useComposerAttachments(
  prompt: string,
  onChangePrompt: (value: string) => void,
): ComposerAttachmentsState {
  const [attachments, setAttachments] = useState<readonly DraftAttachment[]>([]);
  const [preview, setPreview] = useState<AttachmentPreview | undefined>(undefined);
  const attachmentsRef = useRef(attachments);

  // Revoke local preview URLs on unmount only; re-running on every draft change would break
  // thumbnails that are still displayed in the tray.
  useEffect(() => {
    attachmentsRef.current = attachments;
  }, [attachments]);

  useEffect(() => {
    return () => {
      for (const attachment of attachmentsRef.current) {
        if (attachment.localUrl !== undefined) {
          URL.revokeObjectURL(attachment.localUrl);
        }
      }
    };
  }, []);

  const attachmentIdsFor = useCallback(
    (text: string) => promptAttachmentIds(text, attachments),
    [attachments],
  );

  const resourcePathsFor = useCallback((text: string) => workspacePathsInText(text), []);

  const removeAttachment = useCallback(
    (attachment: DraftAttachment) => {
      setAttachments((current) =>
        current.filter((item) => item.attachmentId !== attachment.attachmentId),
      );
      const token = `[${attachment.isImage ? "Image" : "File"}: ${attachment.name}; ref=${attachment.attachmentId}]`;
      const next = prompt
        .split(token)
        .join("")
        .replace(/[ \t]{2,}/g, " ")
        .trim();
      onChangePrompt(next);
      if (attachment.localUrl !== undefined) {
        URL.revokeObjectURL(attachment.localUrl);
      }
      if (preview?.attachmentId === attachment.attachmentId) {
        setPreview(undefined);
      }
    },
    [onChangePrompt, preview?.attachmentId, prompt],
  );

  const canSubmit =
    prompt.trim().length > 0 ||
    attachmentIdsFor(prompt).length > 0 ||
    resourcePathsFor(prompt).length > 0;

  const reset = useCallback(() => {
    for (const attachment of attachments) {
      if (attachment.localUrl !== undefined) {
        URL.revokeObjectURL(attachment.localUrl);
      }
    }
    setAttachments([]);
    setPreview(undefined);
  }, [attachments]);

  return {
    attachments,
    preview,
    setPreview,
    setAttachments,
    removeAttachment,
    attachmentIdsFor,
    resourcePathsFor,
    canSubmit,
    reset,
  };
}
