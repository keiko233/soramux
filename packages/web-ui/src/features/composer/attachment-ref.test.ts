// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  attachmentIdsInText,
  formatAttachmentRef,
  formatFileSize,
  formatWorkspaceRef,
  parsePromptSegments,
  removeAttachmentRefs,
  workspacePathsInText,
} from "./attachment-ref";

describe("attachment refs", () => {
  it("formats image, file, and workspace references", () => {
    expect(
      formatAttachmentRef({
        attachmentId: "att_0199c0de-0000-7000-8000-000000000001",
        name: "image.png",
        isImage: true,
      }),
    ).toBe("[Image: image.png; ref=att_0199c0de-0000-7000-8000-000000000001]");
    expect(
      formatAttachmentRef({
        attachmentId: "att_0199c0de-0000-7000-8000-000000000002",
        name: "spec.pdf",
        isImage: false,
      }),
    ).toBe("[File: spec.pdf; ref=att_0199c0de-0000-7000-8000-000000000002]");
    expect(formatWorkspaceRef("src/main.rs")).toBe("@src/main.rs");
  });

  it("parses mixed text and reference tokens without losing malformed text", () => {
    const id = "att_0199c0de-0000-7000-8000-000000000001";
    const text = `Review [Image: shot.png; ref=${id}] and @src/main.rs [kept]`;
    expect(parsePromptSegments(text)).toEqual([
      { kind: "text", text: "Review " },
      { kind: "image", refId: id, name: "shot.png" },
      { kind: "text", text: " and " },
      { kind: "workspace", path: "src/main.rs", name: "main.rs" },
      { kind: "text", text: " [kept]" },
    ]);
    expect(attachmentIdsInText(text)).toEqual([id]);
    expect(workspacePathsInText(text)).toEqual(["src/main.rs"]);
  });

  it("removes only the requested attachment tokens", () => {
    const keep = "att_0199c0de-0000-7000-8000-000000000001";
    const drop = "att_0199c0de-0000-7000-8000-000000000002";
    const text = `[Image: a.png; ref=${keep}] compare [File: b.pdf; ref=${drop}] now`;
    expect(removeAttachmentRefs(text, drop)).toBe(`[Image: a.png; ref=${keep}] compare now`);
    expect(removeAttachmentRefs(text, keep)).not.toContain(keep);
  });

  it("does not treat email addresses as workspace mentions", () => {
    const text = "mail me at dev@example.com and open @src/main.rs";
    expect(workspacePathsInText(text)).toEqual(["src/main.rs"]);
    expect(parsePromptSegments(text)).toEqual([
      { kind: "text", text: "mail me at dev@example.com and open " },
      { kind: "workspace", path: "src/main.rs", name: "main.rs" },
    ]);
  });

  it("formats byte counts like the composer pills", () => {
    expect(formatFileSize(512)).toBe("512 B");
    expect(formatFileSize(65 * 1024)).toBe("65 KB");
    expect(formatFileSize(1.2 * 1024 * 1024)).toBe("1.2 MB");
    expect(formatFileSize(0)).toBe("0 B");
  });
});
