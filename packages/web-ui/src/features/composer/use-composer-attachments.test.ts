// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { promptAttachmentIds } from "./use-composer-attachments";
import type { DraftAttachment } from "./composer-attachment-tray";

const IMAGE_ID = "att_0199c0de-0000-7000-8000-000000000001";
const FILE_ID = "att_0199c0de-0000-7000-8000-000000000002";
const TRAY_ONLY_ID = "att_0199c0de-0000-7000-8000-000000000003";

function draft(attachmentId: string, status: DraftAttachment["status"] = "ready"): DraftAttachment {
  return {
    attachmentId,
    name: `${attachmentId}.png`,
    mimeType: "image/png",
    sizeBytes: 10,
    isImage: true,
    status,
  };
}

describe("promptAttachmentIds", () => {
  it("unions inline tokens with every ready tray attachment in first-seen order", () => {
    const text = `look [Image: a.png; ref=${IMAGE_ID}] and [File: b.pdf; ref=${FILE_ID}]`;
    expect(
      promptAttachmentIds(text, [draft(TRAY_ONLY_ID), draft(IMAGE_ID), draft(FILE_ID)]),
    ).toEqual([IMAGE_ID, FILE_ID, TRAY_ONLY_ID]);
  });

  it("sends a tray attachment even when its inline pill was deleted", () => {
    expect(promptAttachmentIds("no tokens here", [draft(TRAY_ONLY_ID)])).toEqual([TRAY_ONLY_ID]);
  });

  it("keeps referenced ids but never adds uploading, errored, or pending tray entries", () => {
    const text = `[Image: a.png; ref=${IMAGE_ID}]`;
    expect(
      promptAttachmentIds(text, [
        draft(IMAGE_ID, "uploading"),
        draft(FILE_ID, "error"),
        draft("pending:1234"),
      ]),
    ).toEqual([IMAGE_ID]);
    expect(
      promptAttachmentIds("no tokens", [
        draft(IMAGE_ID, "uploading"),
        draft(FILE_ID, "error"),
        draft("pending:1234"),
      ]),
    ).toEqual([]);
  });

  it("deduplicates repeated inline tokens", () => {
    const text = `[Image: a.png; ref=${IMAGE_ID}] again [Image: a.png; ref=${IMAGE_ID}]`;
    expect(promptAttachmentIds(text, [draft(IMAGE_ID)])).toEqual([IMAGE_ID]);
  });
});
