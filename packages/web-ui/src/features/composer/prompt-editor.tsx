// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Attachment } from "@soramux/proto-ts";
import AtSign from "~icons/solar/mention-circle-linear";
import Download from "~icons/solar/download-minimalistic-linear";
import FileText from "~icons/solar/document-text-linear";
import ImageIcon from "~icons/solar/gallery-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Paperclip from "~icons/solar/paperclip-linear";
import {
  Fragment,
  forwardRef,
  useCallback,
  useEffect,
  useImperativeHandle,
  useLayoutEffect,
  useMemo,
  useRef,
  useState,
  type ClipboardEvent,
  type Dispatch,
  type DragEvent,
  type KeyboardEvent,
  type ReactNode,
  type SetStateAction,
} from "react";
import { getCachedAttachmentObjectUrl, useUploadAttachment } from "../../api/attachments";
import { describeConnectError } from "../../api/errors";
import { useSearchWorkspaceFiles } from "../../api/workspace";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { Kbd } from "../../components/ui/kbd";
import { Popover, PopoverAnchor, PopoverContent } from "../../components/ui/popover";
import { m } from "../../paraglide/messages.js";
import { formatFileSize, parsePromptSegments, type PromptReference } from "./attachment-ref";
import type { DraftAttachment } from "./composer-attachment-tray";

const MAX_ATTACHMENT_BYTES = 16 * 1024 * 1024;

interface MentionCandidate {
  readonly id: string;
  readonly kind: "attachment" | "workspace";
  readonly name: string;
  readonly detail: string;
  readonly token: string;
  readonly isImage: boolean;
}

interface MentionState {
  readonly query: string;
  readonly range: Range;
}

function mentionQueryFromRange(range: Range): string {
  const text = range.startContainer.textContent ?? "";
  return text.slice(range.startOffset, range.endOffset);
}

function attachmentCandidates(attachments: readonly DraftAttachment[]): MentionCandidate[] {
  return attachments
    .filter((attachment) => attachment.status === "ready")
    .map((attachment) => ({
      id: `attachment:${attachment.attachmentId}`,
      kind: "attachment",
      name: attachment.name,
      detail: formatFileSize(attachment.sizeBytes),
      token: `[${attachment.isImage ? "Image" : "File"}: ${attachment.name}; ref=${attachment.attachmentId}]`,
      isImage: attachment.isImage,
    }));
}

function createPill(reference: PromptReference, thumbnailUrl?: string): HTMLSpanElement {
  const pill = document.createElement("span");
  pill.contentEditable = "false";
  pill.dataset.pill = "true";
  pill.dataset.kind = reference.kind;
  if (reference.kind === "workspace") {
    pill.dataset.path = reference.path;
  } else {
    pill.dataset.refId = reference.refId;
  }
  pill.dataset.name = reference.name;
  pill.className =
    reference.kind === "workspace"
      ? "mx-0.5 inline-flex h-5 max-w-full translate-y-px items-center gap-1 bg-ac-soft px-1.5 align-middle font-mono text-[11px] text-ac"
      : "mx-0.5 inline-flex h-5 max-w-full translate-y-px items-center gap-1 bg-s3 px-1.5 align-middle font-mono text-[11px] text-foreground";
  pill.setAttribute("tabindex", "-1");
  if (reference.kind === "image") {
    if (thumbnailUrl === undefined) {
      const thumb = document.createElement("span");
      thumb.className = "flex size-4 shrink-0 items-center justify-center bg-s4 text-[9px]";
      thumb.textContent = "▧";
      pill.append(thumb);
    } else {
      const thumb = document.createElement("img");
      thumb.src = thumbnailUrl;
      thumb.alt = "";
      thumb.className = "size-4 shrink-0 object-cover";
      pill.append(thumb);
    }
  } else if (reference.kind === "workspace") {
    const icon = document.createElement("span");
    icon.textContent = "@";
    icon.className = "text-ac";
    pill.append(icon);
  } else {
    const icon = document.createElement("span");
    icon.textContent = "▤";
    icon.className = "text-tx3";
    pill.append(icon);
  }
  const label = document.createElement("span");
  label.className = "max-w-44 truncate";
  label.textContent = reference.kind === "workspace" ? reference.path : reference.name;
  pill.append(label);
  return pill;
}

function serializeNode(node: Node): string {
  if (node.nodeType === Node.TEXT_NODE) {
    return node.textContent ?? "";
  }
  if (!(node instanceof HTMLElement)) {
    return "";
  }
  if (node.dataset.pill === "true") {
    const kind = node.dataset.kind;
    const name = node.dataset.name ?? "";
    if (kind === "workspace") {
      return `@${node.dataset.path ?? name}`;
    }
    const attachmentId = node.dataset.refId ?? "";
    return `[${kind === "image" ? "Image" : "File"}: ${name}; ref=${attachmentId}]`;
  }
  if (node.tagName === "BR") {
    return "\n";
  }
  const block = node.tagName === "DIV" || node.tagName === "P";
  const content = Array.from(node.childNodes, serializeNode).join("");
  return block ? `${content}\n` : content;
}

function serializeEditor(root: HTMLElement): string {
  return Array.from(root.childNodes, serializeNode)
    .join("")
    .replace(/\n{3,}/g, "\n\n")
    .replace(/\n$/, "");
}

function renderEditor(root: HTMLElement, text: string): void {
  const segments = parsePromptSegments(text);
  const fragment = document.createDocumentFragment();
  for (const segment of segments) {
    if (segment.kind === "text") {
      const lines = segment.text.split("\n");
      lines.forEach((line, index) => {
        if (index > 0) {
          fragment.append(document.createElement("br"));
        }
        if (line.length > 0) {
          fragment.append(document.createTextNode(line));
        }
      });
    } else {
      fragment.append(createPill(segment));
    }
  }
  root.replaceChildren(fragment);
}

function findMentionRange(root: HTMLElement): Range | undefined {
  const selection = window.getSelection();
  if (selection === null || !selection.isCollapsed || selection.rangeCount === 0) {
    return undefined;
  }
  const range = selection.getRangeAt(0);
  if (!root.contains(range.startContainer)) {
    return undefined;
  }
  if (range.startContainer.nodeType !== Node.TEXT_NODE) {
    return undefined;
  }
  const text = range.startContainer.textContent ?? "";
  const offset = range.startOffset;
  const before = text.slice(0, offset);
  const match = /(?:^|\s)@([^\s@]*)$/.exec(before);
  if (match === null) {
    return undefined;
  }
  const query = match[1] ?? "";
  const start = offset - query.length - 1;
  const mention = document.createRange();
  mention.setStart(range.startContainer, start);
  mention.setEnd(range.startContainer, offset);
  return mention;
}

function insertNodeAtCaret(
  root: HTMLElement,
  node: Node,
  selection: Selection,
  suffix = " ",
): void {
  if (selection.rangeCount === 0 || !root.contains(selection.getRangeAt(0).startContainer)) {
    if (suffix.length > 0) {
      root.append(node, document.createTextNode(suffix));
    } else {
      root.append(node);
    }
    const range = document.createRange();
    range.selectNodeContents(root);
    range.collapse(false);
    selection.removeAllRanges();
    selection.addRange(range);
    return;
  }
  const range = selection.getRangeAt(0);
  range.deleteContents();
  range.insertNode(node);
  const tail = suffix.length === 0 ? node : document.createTextNode(suffix);
  if (suffix.length > 0) {
    node.parentNode?.insertBefore(tail, node.nextSibling);
  }
  range.setStartAfter(tail);
  range.collapse(true);
  selection.removeAllRanges();
  selection.addRange(range);
}

function filesFromClipboard(event: ClipboardEvent<HTMLDivElement>): File[] {
  const files: File[] = [];
  for (const item of Array.from(event.clipboardData.items)) {
    if (item.kind === "file") {
      const file = item.getAsFile();
      if (file !== null) {
        files.push(file);
      }
    }
  }
  return files;
}

function readFileBase64(file: File): Promise<Uint8Array> {
  return file.arrayBuffer().then((buffer) => new Uint8Array(buffer));
}

function draftReference(attachment: DraftAttachment): PromptReference {
  return {
    kind: attachment.isImage ? "image" : "file",
    refId: attachment.attachmentId,
    name: attachment.name,
  };
}

interface RunningDispatchActions {
  readonly canDispatch: boolean;
  readonly busy: boolean;
  readonly onQueue: () => void;
  readonly onSteerNow: () => void;
}

export interface PromptEditorProps {
  readonly value: string;
  readonly onChange: (value: string) => void;
  readonly attachments: readonly DraftAttachment[];
  readonly onAttachmentsChange: Dispatch<SetStateAction<readonly DraftAttachment[]>>;
  readonly onSubmit: () => void;
  readonly disabled?: boolean;
  readonly placeholder: string;
  readonly labelledBy?: string;
  readonly sessionId?: string;
  readonly projectId?: string;
  readonly className?: string;
  readonly minHeightClassName?: string;
  readonly footer?: ReactNode;
  readonly queueDrawer?: ReactNode;
  readonly runningActions?: RunningDispatchActions;
  readonly autoFocus?: boolean;
}

export interface PromptEditorHandle {
  readonly insertAttachment: (attachment: DraftAttachment) => void;
  readonly focus: () => void;
}

/**
 * Rich composer editor: text plus atomic inline attachment/workspace pills.
 *
 * Paste, drop, and `@` mentions upload or resolve files through the API layer and insert
 * `contentEditable=false` pills at the caret. The serialized prompt always carries canonical
 * `[Image: …; ref=att_…]` / `[File: …; ref=att_…]` / `@relative/path` tokens.
 */
export const PromptEditor = forwardRef<PromptEditorHandle, PromptEditorProps>(function PromptEditor(
  {
    value,
    onChange,
    attachments,
    onAttachmentsChange,
    onSubmit,
    disabled = false,
    placeholder,
    labelledBy,
    sessionId,
    projectId,
    className,
    minHeightClassName = "min-h-12",
    footer,
    queueDrawer,
    runningActions,
    autoFocus = false,
  },
  ref,
) {
  const editorRef = useRef<HTMLDivElement>(null);
  const fileInputRef = useRef<HTMLInputElement>(null);
  const composingRef = useRef(false);
  const lastValueRef = useRef(value);
  const captureDropRef = useRef<Range | undefined>(undefined);
  const [dragging, setDragging] = useState(false);
  const [, setUploadError] = useState<string | undefined>(undefined);
  const [mention, setMention] = useState<MentionState | undefined>(undefined);
  const [mentionIndex, setMentionIndex] = useState(0);
  const upload = useUploadAttachment();
  const search = useSearchWorkspaceFiles({
    ...(sessionId === undefined ? {} : { sessionId }),
    ...(projectId === undefined ? {} : { projectId }),
    query: mention?.query ?? "",
    enabled: mention !== undefined,
  });

  const candidates = useMemo<MentionCandidate[]>(() => {
    const known = attachmentCandidates(attachments);
    const query = (mention?.query ?? "").toLowerCase();
    const filteredKnown =
      query.length === 0
        ? known
        : known.filter(
            (candidate) =>
              candidate.name.toLowerCase().includes(query) ||
              candidate.id.toLowerCase().includes(query),
          );
    const workspace = (search.data?.files ?? []).map((file) => ({
      id: `workspace:${file.relativePath}`,
      kind: "workspace" as const,
      name: file.name,
      detail: file.relativePath,
      token: `@${file.relativePath}`,
      isImage: false,
    }));
    return [...filteredKnown, ...workspace].slice(0, 12);
  }, [attachments, mention?.query, search.data?.files]);

  useEffect(() => {
    setMentionIndex(0);
  }, [candidates.length]);

  useEffect(() => {
    if (autoFocus) {
      editorRef.current?.focus();
    }
  }, [autoFocus]);

  useLayoutEffect(() => {
    const root = editorRef.current;
    if (root === null || (value === lastValueRef.current && root.childNodes.length > 0)) {
      return;
    }
    lastValueRef.current = value;
    renderEditor(root, value);
  }, [value]);

  const update = useCallback(() => {
    const root = editorRef.current;
    if (root === null) {
      return;
    }
    const next = serializeEditor(root);
    lastValueRef.current = next;
    onChange(next);
    const range = findMentionRange(root);
    setMention(range === undefined ? undefined : { query: mentionQueryFromRange(range), range });
  }, [onChange]);

  const insertReference = useCallback(
    (reference: PromptReference, replaceMention = false) => {
      const root = editorRef.current;
      if (root === null) {
        return;
      }
      const selection = window.getSelection();
      if (selection === null) {
        return;
      }
      if (replaceMention && mention !== undefined) {
        selection.removeAllRanges();
        selection.addRange(mention.range);
      }
      const thumbnail =
        reference.kind === "image"
          ? (attachments.find((attachment) => attachment.attachmentId === reference.refId)
              ?.localUrl ?? getCachedAttachmentObjectUrl(reference.refId))
          : undefined;
      insertNodeAtCaret(root, createPill(reference, thumbnail), selection);
      setMention(undefined);
      root.focus();
      update();
    },
    [attachments, mention, update],
  );

  useImperativeHandle(
    ref,
    () => ({
      insertAttachment(attachment) {
        insertReference(draftReference(attachment));
      },
      focus() {
        editorRef.current?.focus();
      },
    }),
    [insertReference],
  );

  const uploadFiles = useCallback(
    async (files: readonly File[], captureRange = true) => {
      if (files.length === 0) {
        return;
      }
      setUploadError(undefined);
      const pending = files.map<DraftAttachment>((file) => ({
        attachmentId: `pending:${crypto.randomUUID()}`,
        name: file.name || "attachment",
        mimeType: file.type || "application/octet-stream",
        sizeBytes: file.size,
        isImage: file.type.startsWith("image/"),
        status: "uploading",
        ...(file.type.startsWith("image/") ? { localUrl: URL.createObjectURL(file) } : {}),
      }));
      onAttachmentsChange((current) => [...current, ...pending]);
      const targetRange =
        captureRange && window.getSelection()?.rangeCount === 1
          ? (window.getSelection()?.getRangeAt(0).cloneRange() ?? undefined)
          : captureDropRef.current;
      captureDropRef.current = undefined;
      for (const [index, file] of files.entries()) {
        const draft = pending[index];
        if (draft === undefined) {
          continue;
        }
        if (file.size > MAX_ATTACHMENT_BYTES) {
          onAttachmentsChange((current: readonly DraftAttachment[]) =>
            current.map((attachment: DraftAttachment) =>
              attachment.attachmentId === draft.attachmentId
                ? { ...attachment, status: "error", error: m.composer_attachment_too_large() }
                : attachment,
            ),
          );
          continue;
        }
        try {
          const data = await readFileBase64(file);
          const uploaded: Attachment = await upload.mutateAsync({
            name: draft.name,
            mimeType: draft.mimeType,
            data,
          });
          onAttachmentsChange((current: readonly DraftAttachment[]) => {
            const ready: DraftAttachment = {
              ...draft,
              attachmentId: uploaded.attachmentId,
              name: uploaded.name,
              mimeType: uploaded.mimeType,
              sizeBytes: Number(uploaded.sizeBytes),
              isImage: uploaded.isImage,
              status: "ready",
            };
            return current.map((attachment: DraftAttachment) =>
              attachment.attachmentId === draft.attachmentId ? ready : attachment,
            );
          });
          const editor = editorRef.current;
          if (editor !== null) {
            const pill = createPill(
              draftReference({
                ...draft,
                attachmentId: uploaded.attachmentId,
                name: uploaded.name,
                mimeType: uploaded.mimeType,
                sizeBytes: Number(uploaded.sizeBytes),
                isImage: uploaded.isImage,
              }),
              pending[index]?.localUrl ?? getCachedAttachmentObjectUrl(uploaded.attachmentId),
            );
            if (targetRange !== undefined && editor.contains(targetRange.startContainer)) {
              targetRange.deleteContents();
              targetRange.insertNode(pill);
              const tail = document.createTextNode(" ");
              pill.parentNode?.insertBefore(tail, pill.nextSibling);
              targetRange.setStartAfter(tail);
              targetRange.collapse(true);
            } else {
              editor.append(pill, document.createTextNode(" "));
            }
            editor.focus();
            const selection = window.getSelection();
            if (selection !== null && targetRange !== undefined) {
              selection.removeAllRanges();
              selection.addRange(targetRange);
            }
            update();
          }
        } catch (error) {
          const message = describeConnectError(error);
          setUploadError(message);
          onAttachmentsChange((current: readonly DraftAttachment[]) =>
            current.map((attachment: DraftAttachment) =>
              attachment.attachmentId === draft.attachmentId
                ? { ...attachment, status: "error", error: message }
                : attachment,
            ),
          );
        }
      }
    },
    [onAttachmentsChange, update, upload],
  );

  const handleKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    if (event.nativeEvent.isComposing || composingRef.current || event.keyCode === 229) {
      return;
    }
    if (mention !== undefined && candidates.length > 0) {
      if (event.key === "ArrowDown") {
        event.preventDefault();
        setMentionIndex((current) => (current + 1) % candidates.length);
        return;
      }
      if (event.key === "ArrowUp") {
        event.preventDefault();
        setMentionIndex((current) => (current - 1 + candidates.length) % candidates.length);
        return;
      }
      if (event.key === "Enter" || event.key === "Tab") {
        event.preventDefault();
        const candidate = candidates[mentionIndex];
        if (candidate !== undefined) {
          if (candidate.kind === "workspace") {
            insertReference(
              {
                kind: "workspace",
                path: candidate.token.slice(1),
                name: candidate.name,
              },
              true,
            );
          } else {
            const attachment = attachments.find(
              (item) => `attachment:${item.attachmentId}` === candidate.id,
            );
            if (attachment !== undefined) {
              insertReference(
                {
                  kind: attachment.isImage ? "image" : "file",
                  refId: attachment.attachmentId,
                  name: attachment.name,
                },
                true,
              );
            }
          }
        }
        return;
      }
      if (event.key === "Escape") {
        event.preventDefault();
        setMention(undefined);
        return;
      }
    }
    if (event.key === "Enter" && (event.metaKey || event.ctrlKey) && event.shiftKey) {
      if (runningActions !== undefined) {
        event.preventDefault();
        if (!disabled && runningActions.canDispatch && !runningActions.busy) {
          runningActions.onSteerNow();
        }
        return;
      }
    }
    if (event.key === "Enter" && !event.shiftKey) {
      event.preventDefault();
      if (!disabled) {
        if (runningActions !== undefined && !value.trimStart().startsWith("/")) {
          if (runningActions.canDispatch && !runningActions.busy) {
            runningActions.onQueue();
          }
        } else {
          onSubmit();
        }
      }
    }
  };

  const handlePaste = (event: ClipboardEvent<HTMLDivElement>) => {
    const files = filesFromClipboard(event);
    if (files.length > 0) {
      event.preventDefault();
      void uploadFiles(files);
      return;
    }
    const text = event.clipboardData.getData("text/plain");
    if (text.length === 0) {
      return;
    }
    event.preventDefault();
    const root = editorRef.current;
    const selection = window.getSelection();
    if (root === null || selection === null) {
      return;
    }
    const textNode = document.createTextNode(text.replace(/\r\n/g, "\n"));
    insertNodeAtCaret(root, textNode, selection);
    update();
  };

  const handleDrop = (event: DragEvent<HTMLDivElement>) => {
    event.preventDefault();
    setDragging(false);
    const files = Array.from(event.dataTransfer.files);
    if (files.length > 0) {
      const range = document.caretRangeFromPoint?.(event.clientX, event.clientY) ?? undefined;
      if (range !== undefined && editorRef.current?.contains(range.startContainer) === true) {
        captureDropRef.current = range;
      }
      void uploadFiles(files);
    }
  };

  return (
    <Popover
      open={mention !== undefined}
      onOpenChange={(open) => {
        if (!open) {
          setMention(undefined);
        }
      }}
    >
      <PopoverAnchor asChild>
        <div
          className={cn("relative", dragging && "ring-2 ring-ring/50 ring-inset", className)}
          onDragOver={(event) => {
            if (event.dataTransfer.types.includes("Files")) {
              event.preventDefault();
              setDragging(true);
            }
          }}
          onDragLeave={() => setDragging(false)}
          onDrop={handleDrop}
        >
          {queueDrawer}
          <div
            ref={editorRef}
            role="textbox"
            aria-multiline="true"
            aria-labelledby={labelledBy}
            aria-placeholder={placeholder}
            contentEditable={!disabled}
            suppressContentEditableWarning
            data-placeholder={placeholder}
            onInput={update}
            onKeyDown={handleKeyDown}
            onPaste={handlePaste}
            onCompositionStart={() => {
              composingRef.current = true;
            }}
            onCompositionEnd={() => {
              composingRef.current = false;
              update();
            }}
            onBlur={() => setMention(undefined)}
            className={cn(
              "max-h-60 w-full overflow-y-auto px-4 pt-3 pb-2 text-sm leading-[22px] break-words whitespace-pre-wrap text-foreground outline-none empty:before:pointer-events-none empty:before:text-tx3 empty:before:content-[attr(data-placeholder)]",
              minHeightClassName,
              disabled && "opacity-60",
            )}
          />
          <div className="flex flex-wrap items-center gap-2 px-3 pt-2 pb-3">
            <Button
              type="button"
              variant="ghost"
              size="icon"
              aria-label={m.composer_attach_files()}
              title={m.composer_attach_files()}
              disabled={disabled}
              className="text-tx2"
              onClick={() => fileInputRef.current?.click()}
            >
              {upload.isPending ? (
                <Loader2 className="size-4 animate-spin" />
              ) : (
                <Paperclip className="size-4" />
              )}
            </Button>
            <input
              ref={fileInputRef}
              type="file"
              multiple
              hidden
              aria-label={m.composer_attach_files()}
              onChange={(event) => {
                const files = Array.from(event.target.files ?? []);
                event.target.value = "";
                void uploadFiles(files);
              }}
            />
            <Button
              type="button"
              variant="ghost"
              size="icon"
              aria-label={m.composer_mention_files()}
              title={m.composer_mention_files()}
              disabled={disabled}
              className="text-tx2"
              onClick={() => {
                const root = editorRef.current;
                if (root === null) {
                  return;
                }
                root.focus();
                const selection = window.getSelection();
                if (selection === null) {
                  return;
                }
                const current = selection.rangeCount > 0 ? selection.getRangeAt(0) : null;
                if (current === null || !root.contains(current.startContainer)) {
                  const range = document.createRange();
                  range.selectNodeContents(root);
                  range.collapse(false);
                  selection.removeAllRanges();
                  selection.addRange(range);
                }
                const node = document.createTextNode("@");
                const active = selection.rangeCount > 0 ? selection.getRangeAt(0) : null;
                if (active === null) {
                  return;
                }
                active.insertNode(node);
                active.setStartAfter(node);
                active.collapse(true);
                selection.removeAllRanges();
                selection.addRange(active);
                update();
              }}
            >
              <AtSign className="size-4" />
            </Button>
            <span className="mx-1 h-4 w-px bg-bg" aria-hidden="true" />
            {footer}
            {runningActions !== undefined ? (
              <div className="flex items-center gap-1.5">
                <Button
                  type="button"
                  variant="default"
                  size="sm"
                  disabled={disabled || !runningActions.canDispatch || runningActions.busy}
                  onClick={runningActions.onQueue}
                >
                  {m.spec02_queue_button()}
                  <Kbd>⏎</Kbd>
                </Button>
                <Button
                  type="button"
                  variant="primary"
                  size="sm"
                  disabled={disabled || !runningActions.canDispatch || runningActions.busy}
                  onClick={runningActions.onSteerNow}
                >
                  {m.spec02_steer_now_button()}
                  <Kbd>⌘⇧⏎</Kbd>
                </Button>
              </div>
            ) : null}
          </div>
          {sessionId !== undefined && value.trimStart().startsWith("/") ? (
            <p className="px-4 pb-2.5 font-mono text-[11px] leading-4 text-tx3">
              {m.spec02_slash_hint()}
            </p>
          ) : null}
          {dragging ? (
            <div className="pointer-events-none absolute inset-0 flex flex-col items-center justify-center gap-1.5 border border-dashed border-ac bg-ac-soft text-[13px] font-medium text-foreground">
              <Download className="size-5 text-ac" aria-hidden="true" />
              <span>{m.composer_drop_files()}</span>
            </div>
          ) : null}
        </div>
      </PopoverAnchor>
      <PopoverContent
        side="top"
        align="start"
        className="w-96 border-0 bg-popover p-1 shadow-soft"
        onOpenAutoFocus={(event) => event.preventDefault()}
      >
        {candidates.length === 0 ? (
          <p className="px-3 py-2 text-xs text-tx3">
            {mention?.query.length === 0
              ? m.composer_mention_no_attachments()
              : m.composer_mention_no_matches()}
          </p>
        ) : (
          <div role="listbox" className="max-h-64 overflow-y-auto">
            {candidates.some((candidate) => candidate.kind === "attachment") ? (
              <div className="px-2 pt-2 pb-1 text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.composer_mention_attachments()}
              </div>
            ) : null}
            {candidates.map((candidate, index) => (
              <Fragment key={candidate.id}>
                {candidate.kind === "workspace" &&
                (index === 0 || candidates[index - 1]?.kind === "attachment") ? (
                  <div className="px-2 pt-2 pb-1 text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
                    {m.composer_mention_workspace()}
                  </div>
                ) : null}
                <button
                  type="button"
                  role="option"
                  aria-selected={index === mentionIndex}
                  onMouseDown={(event) => event.preventDefault()}
                  onMouseEnter={() => setMentionIndex(index)}
                  onClick={() => {
                    if (candidate.kind === "workspace") {
                      insertReference(
                        {
                          kind: "workspace",
                          path: candidate.token.slice(1),
                          name: candidate.name,
                        },
                        true,
                      );
                    } else {
                      const attachment = attachments.find(
                        (item) => `attachment:${item.attachmentId}` === candidate.id,
                      );
                      if (attachment !== undefined) {
                        insertReference(
                          {
                            kind: attachment.isImage ? "image" : "file",
                            refId: attachment.attachmentId,
                            name: attachment.name,
                          },
                          true,
                        );
                      }
                    }
                  }}
                  className={cn(
                    "flex min-h-7 w-full items-center gap-2 px-2 text-left text-[13px] transition-colors hover:bg-s4",
                    index === mentionIndex && "bg-s4",
                  )}
                >
                  {candidate.isImage ? (
                    <ImageIcon className="size-4 shrink-0 text-tx2" />
                  ) : (
                    <FileText className="size-4 shrink-0 text-tx2" />
                  )}
                  {candidate.kind === "workspace" ? (
                    <span className="min-w-0 flex-1 truncate font-mono text-xs">
                      <span className="text-tx3">
                        {candidate.detail.slice(0, candidate.detail.lastIndexOf("/") + 1)}
                      </span>
                      <span className="text-foreground">{candidate.name}</span>
                    </span>
                  ) : (
                    <>
                      <span className="min-w-0 flex-1 truncate text-foreground">
                        {candidate.name}
                      </span>
                      <span className="shrink-0 text-[11px] text-tx3">
                        {m.composer_mention_attached()}
                      </span>
                    </>
                  )}
                  {index === mentionIndex ? <Kbd>⏎</Kbd> : null}
                </button>
              </Fragment>
            ))}
          </div>
        )}
      </PopoverContent>
    </Popover>
  );
});
