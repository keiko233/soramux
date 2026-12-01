// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { GetPrStatusResponseSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import {
  formatPrBadge,
  normalizePrCiState,
  normalizePrState,
  prCiLabel,
  prCiTone,
  prStateLabel,
  prStateTone,
} from "./pr-status";

describe("PR state formatting", () => {
  it("normalizes GitHub states", () => {
    expect(normalizePrState(" open ")).toBe("OPEN");
    expect(normalizePrState("Merged")).toBe("MERGED");
    expect(normalizePrState("closed")).toBe("CLOSED");
    expect(normalizePrState("draft")).toBe("UNKNOWN");
  });

  it("maps PR states to badge tones", () => {
    expect(prStateTone("OPEN")).toBe("running");
    expect(prStateTone("MERGED")).toBe("info");
    expect(prStateTone("CLOSED")).toBe("danger");
    expect(prStateTone("")).toBe("neutral");
    expect(prStateLabel("merged")).toBe("MERGED");
  });
});

describe("CI status formatting", () => {
  it("normalizes common gh CI states", () => {
    expect(normalizePrCiState("passing")).toBe("passing");
    expect(normalizePrCiState("success")).toBe("passing");
    expect(normalizePrCiState("failing")).toBe("failing");
    expect(normalizePrCiState("in_progress")).toBe("pending");
    expect(normalizePrCiState("queued")).toBe("pending");
    expect(normalizePrCiState("")).toBe("unknown");
  });

  it("maps CI states to badge tones and labels", () => {
    expect(prCiTone("success")).toBe("running");
    expect(prCiTone("failure")).toBe("danger");
    expect(prCiTone("pending")).toBe("warning");
    expect(prCiTone("unknown")).toBe("neutral");
    expect(prCiLabel("passing")).toBe("CI passing");
    expect(prCiLabel("")).toBe("CI unknown");
  });

  it("formats the compact PR badge", () => {
    const status = create(GetPrStatusResponseSchema, {
      hasPr: true,
      prNumber: 42,
      state: "open",
      ciStatus: "failing",
      url: "https://example.com/pr/42",
    });
    expect(formatPrBadge(status)).toBe("#42 OPEN · CI failing");
  });
});
