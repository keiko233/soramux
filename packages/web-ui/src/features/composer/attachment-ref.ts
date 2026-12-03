// SPDX-License-Identifier: AGPL-3.0-or-later

interface ImageAttachmentRef {
  readonly kind: "image";
  readonly refId: string;
  readonly name: string;
}

interface FileAttachmentRef {
  readonly kind: "file";
  readonly refId: string;
  readonly name: string;
}

interface WorkspaceFileRef {
  readonly kind: "workspace";
  readonly path: string;
  readonly name: string;
}

type AttachmentRef = ImageAttachmentRef | FileAttachmentRef;
export type PromptReference = AttachmentRef | WorkspaceFileRef;

interface PromptTextSegment {
  readonly kind: "text";
  readonly text: string;
}

export type PromptSegment = PromptTextSegment | PromptReference;

const ATTACHMENT_TOKEN_SOURCE = String.raw`\[(Image|File): ([^\]\r\n;]+); ref=(att_[0-9a-fA-F-]+)\]`;
const WORKSPACE_TOKEN_SOURCE = String.raw`(?:^|(?<=\s))@([^\s@]+)`;

const TOKEN_PATTERN = new RegExp(`${ATTACHMENT_TOKEN_SOURCE}|${WORKSPACE_TOKEN_SOURCE}`, "g");
const ATTACHMENT_TOKEN_PATTERN = new RegExp(ATTACHMENT_TOKEN_SOURCE, "g");

/**
 * Formats the canonical inline token for an uploaded attachment.
 * The daemon enriches prompts with matching ids, so this token is safe for all ACP agents.
 */
export function formatAttachmentRef(attachment: {
  readonly attachmentId: string;
  readonly name: string;
  readonly isImage: boolean;
}): string {
  return `[${attachment.isImage ? "Image" : "File"}: ${attachment.name}; ref=${attachment.attachmentId}]`;
}

/** Formats the canonical inline token for a workspace-relative file. */
export function formatWorkspaceRef(relativePath: string): string {
  return `@${relativePath}`;
}

/**
 * Parses prompt text into plain-text and inline-reference segments.
 * Unknown or malformed bracket tokens stay literal text.
 */
export function parsePromptSegments(text: string): PromptSegment[] {
  const segments: PromptSegment[] = [];
  let cursor = 0;
  for (const match of text.matchAll(TOKEN_PATTERN)) {
    const index = match.index;
    if (index === undefined) {
      continue;
    }
    if (index > cursor) {
      segments.push({ kind: "text", text: text.slice(cursor, index) });
    }
    const imageOrFile = match[1];
    const name = match[2];
    const attachmentId = match[3];
    const workspacePath = match[4];
    if (
      imageOrFile !== undefined &&
      name !== undefined &&
      attachmentId !== undefined &&
      attachmentId.startsWith("att_")
    ) {
      segments.push({
        kind: imageOrFile === "Image" ? "image" : "file",
        refId: attachmentId,
        name,
      });
    } else if (workspacePath !== undefined && workspacePath.length > 0) {
      segments.push({
        kind: "workspace",
        path: workspacePath,
        name: workspacePath.split("/").at(-1) ?? workspacePath,
      });
    } else {
      segments.push({ kind: "text", text: match[0] });
    }
    cursor = index + match[0].length;
  }
  if (cursor < text.length) {
    segments.push({ kind: "text", text: text.slice(cursor) });
  }
  return segments;
}

/** Returns every uploaded-attachment id referenced by inline tokens. */
export function attachmentIdsInText(text: string): string[] {
  const ids: string[] = [];
  for (const segment of parsePromptSegments(text)) {
    if ((segment.kind === "image" || segment.kind === "file") && !ids.includes(segment.refId)) {
      ids.push(segment.refId);
    }
  }
  return ids;
}

/** Returns every workspace-relative path referenced by inline tokens. */
export function workspacePathsInText(text: string): string[] {
  const paths: string[] = [];
  for (const segment of parsePromptSegments(text)) {
    if (segment.kind === "workspace" && !paths.includes(segment.path)) {
      paths.push(segment.path);
    }
  }
  return paths;
}

/**
 * Removes every inline token for one attachment id while preserving surrounding text.
 * This keeps the visible draft synchronized when the tray removes an attachment.
 */
export function removeAttachmentRefs(text: string, attachmentId: string): string {
  return text
    .replace(ATTACHMENT_TOKEN_PATTERN, (token, imageOrFile, _name, refId) =>
      (imageOrFile === "Image" || imageOrFile === "File") && refId === attachmentId ? "" : token,
    )
    .replace(/[ \t]{2,}/g, " ")
    .trim();
}

/** Human-readable byte count used by pills and file cards. */
export function formatFileSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) {
    return "0 B";
  }
  if (bytes < 1024) {
    return `${Math.round(bytes)} B`;
  }
  const units = ["KB", "MB", "GB", "TB"];
  let value = bytes / 1024;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const decimals = value >= 10 ? 0 : value >= 1 ? 1 : 2;
  return `${value.toFixed(decimals).replace(/\.0+$/, "")} ${units[unit]}`;
}
