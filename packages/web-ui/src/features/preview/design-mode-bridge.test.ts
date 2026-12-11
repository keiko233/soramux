// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import {
  DESIGN_ELEMENT_PICKED_MESSAGE_TYPE,
  DESIGN_MODE_SET_MESSAGE_TYPE,
  buildPreviewFrameUrl,
  extractPreviewOrigin,
  formatPickedElementPrompt,
  parseDesignElementPickedEvent,
} from "./design-mode-bridge";

const PREVIEW_URL = "http://127.0.0.1:49152/?__soramux_preview_ticket=tkt_abc123";
const PREVIEW_ORIGIN = "http://127.0.0.1:49152";

describe("design-mode-bridge", () => {
  it("extracts isolated preview origin and rejects invalid schemes", () => {
    expect(DESIGN_MODE_SET_MESSAGE_TYPE).toBe("soramux:design-mode-set");
    expect(extractPreviewOrigin(PREVIEW_URL)).toBe(PREVIEW_ORIGIN);
    expect(extractPreviewOrigin("javascript:alert(1)")).toBeUndefined();
    expect(extractPreviewOrigin("")).toBeUndefined();
    expect(extractPreviewOrigin(undefined)).toBeUndefined();
  });

  it("confines iframe navigation paths to the preview origin while preserving the ticket", () => {
    expect(buildPreviewFrameUrl(PREVIEW_URL, "/checkout?step=2")).toBe(
      "http://127.0.0.1:49152/checkout?step=2&__soramux_preview_ticket=tkt_abc123",
    );
    expect(buildPreviewFrameUrl(PREVIEW_URL, "settings")).toBe(
      "http://127.0.0.1:49152/settings?__soramux_preview_ticket=tkt_abc123",
    );
    // Blocks scheme-relative cross-origin escapes (`//evil.invalid/steal`).
    expect(buildPreviewFrameUrl(PREVIEW_URL, "//evil.invalid/steal")).toBe(
      "http://127.0.0.1:49152/?__soramux_preview_ticket=tkt_abc123",
    );
  });

  it("rejects MessageEvents from mismatched origins or malformed payloads", () => {
    const validData = {
      type: DESIGN_ELEMENT_PICKED_MESSAGE_TYPE,
      element: {
        selector: "button.primary",
        tagName: "button",
        boundingBox: { x: 10, y: 20, width: 120, height: 36 },
        computedStyles: { color: "rgb(255, 255, 255)" },
      },
    };

    expect(
      parseDesignElementPickedEvent(
        { origin: "http://127.0.0.1:59999", data: validData },
        PREVIEW_ORIGIN,
      ),
    ).toBeUndefined();
    expect(
      parseDesignElementPickedEvent({ origin: PREVIEW_ORIGIN, data: validData }, undefined),
    ).toBeUndefined();
    expect(
      parseDesignElementPickedEvent(
        { origin: PREVIEW_ORIGIN, data: { type: "other:event" } },
        PREVIEW_ORIGIN,
      ),
    ).toBeUndefined();
    expect(
      parseDesignElementPickedEvent(
        {
          origin: PREVIEW_ORIGIN,
          data: {
            type: DESIGN_ELEMENT_PICKED_MESSAGE_TYPE,
            element: {
              selector: "",
              tagName: "div",
              boundingBox: { x: 0, y: 0, width: 1, height: 1 },
            },
          },
        },
        PREVIEW_ORIGIN,
      ),
    ).toBeUndefined();
  });

  it("parses, scrubs secrets, and formats structured Markdown for the session composer", () => {
    const picked = parseDesignElementPickedEvent(
      {
        origin: PREVIEW_ORIGIN,
        data: {
          type: DESIGN_ELEMENT_PICKED_MESSAGE_TYPE,
          element: {
            selector: "form.checkout > button.cta",
            tagName: "BUTTON",
            classes: ["cta", "btn-lg"],
            textExcerpt: "Pay now Bearer supersecretjwtvalue12345",
            frameworkSource: "src/checkout/CheckoutForm.tsx:74",
            pagePath: "/checkout?__soramux_preview_ticket=tkt_abc123",
            boundingBox: { x: 240.4, y: 511.8, width: 164.2, height: 40 },
            computedStyles: {
              display: "inline-flex",
              color: "rgb(255, 255, 255)",
              backgroundColor: "rgb(14, 165, 233)",
              fontSize: "14px",
              padding: "10px 20px",
              margin: "0px",
            },
          },
        },
      },
      PREVIEW_ORIGIN,
    );

    expect(picked).toBeDefined();
    expect(picked?.tagName).toBe("button");
    expect(picked?.textExcerpt).toBe("Pay now [redacted]");
    expect(picked?.pagePath).toBe("/checkout");
    expect(picked?.boundingBox).toEqual({ x: 240, y: 512, width: 164, height: 40 });

    const markdown = formatPickedElementPrompt(
      picked!,
      "Make the CTA button full-width on mobile and increase font-weight to 600.",
    );
    expect(markdown).toContain(
      "### Visual Design Target (`<button>` · `form.checkout > button.cta`)",
    );
    expect(markdown).toContain("- **Source**: `src/checkout/CheckoutForm.tsx:74`");
    expect(markdown).toContain("- **Route**: `/checkout`");
    expect(markdown).toContain("- **Bounding Box**: `164 × 40 px` at `(240, 512)`");
    expect(markdown).toContain("`background-color: rgb(14, 165, 233)`");
    expect(markdown).toContain("`padding: 10px 20px`");
    expect(markdown).toContain(
      "**Requested change**: Make the CTA button full-width on mobile and increase font-weight to 600.",
    );
    expect(markdown).not.toContain("supersecretjwtvalue");
    expect(markdown).not.toContain("tkt_abc123");
  });
});
