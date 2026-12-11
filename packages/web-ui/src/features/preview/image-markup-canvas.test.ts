// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it, vi } from "vitest";
import {
  appendAnnotation,
  clampUnit,
  computeArrowHeadPoints,
  deriveAnnotatedFileName,
  normalizeRectBounds,
  renderAnnotationsToContext,
  undoAnnotation,
  type MarkupAnnotation,
  type MarkupTool,
} from "./image-markup-canvas";

describe("image-markup-canvas geometry & history", () => {
  it("clamps normalized coordinates and computes positive rectangle bounds regardless of drag direction", () => {
    const tools: readonly MarkupTool[] = ["rectangle", "arrow", "text"];
    expect(tools).toHaveLength(3);
    expect(clampUnit(-0.4)).toBe(0);
    expect(clampUnit(1.7)).toBe(1);
    expect(clampUnit(Number.NaN)).toBe(0);

    const bounds = normalizeRectBounds({ x1: 0.8, y1: 0.75, x2: 0.2, y2: 0.25 }, 1000, 800);
    expect(bounds.x).toBeCloseTo(200, 5);
    expect(bounds.y).toBeCloseTo(200, 5);
    expect(bounds.width).toBeCloseTo(600, 5);
    expect(bounds.height).toBeCloseTo(400, 5);
  });

  it("computes symmetric arrowhead wings pointing back toward the origin", () => {
    const [wingA, wingB] = computeArrowHeadPoints(0, 0, 100, 0, 20);
    expect(wingA.x).toBeLessThan(100);
    expect(wingB.x).toBeLessThan(100);
    expect(wingA.y).toBeCloseTo(-wingB.y, 5);
  });

  it("appends valid annotations, filters accidental micro-clicks, and supports non-destructive undo", () => {
    let history: readonly MarkupAnnotation[] = [];

    // Zero-span drag is ignored.
    history = appendAnnotation(history, {
      kind: "rectangle",
      x1: 0.3,
      y1: 0.3,
      x2: 0.301,
      y2: 0.301,
      color: "#ef4444",
    });
    expect(history).toHaveLength(0);

    // Blank text callout is ignored.
    history = appendAnnotation(history, {
      kind: "text",
      x: 0.5,
      y: 0.5,
      text: "   ",
      color: "#ef4444",
    });
    expect(history).toHaveLength(0);

    history = appendAnnotation(history, {
      kind: "rectangle",
      x1: 0.1,
      y1: 0.2,
      x2: 0.4,
      y2: 0.6,
      color: "#ef4444",
    });
    history = appendAnnotation(history, {
      kind: "arrow",
      x1: 0.7,
      y1: 0.2,
      x2: 0.45,
      y2: 0.35,
      color: "#38bdf8",
    });
    history = appendAnnotation(history, {
      kind: "text",
      x: 0.72,
      y: 0.18,
      text: "  Misaligned button padding  ",
      color: "#f59e0b",
    });
    expect(history).toHaveLength(3);
    expect(history[2]).toEqual({
      kind: "text",
      x: 0.72,
      y: 0.18,
      text: "Misaligned button padding",
      color: "#f59e0b",
    });

    history = undoAnnotation(history);
    expect(history).toHaveLength(2);
    expect(history.map((item) => item.kind)).toEqual(["rectangle", "arrow"]);
  });

  it("derives clean `-annotated.png` filenames without double-suffixing", () => {
    expect(deriveAnnotatedFileName("checkout-bug.jpg")).toBe("checkout-bug-annotated.png");
    expect(deriveAnnotatedFileName("checkout-bug-annotated.png")).toBe(
      "checkout-bug-annotated.png",
    );
    expect(deriveAnnotatedFileName("")).toBe("screenshot-annotated.png");
  });

  it("renders rectangles, arrows, and text callouts onto a 2D canvas context", () => {
    const strokeRect = vi.fn();
    const fillRect = vi.fn();
    const fillText = vi.fn();
    const stroke = vi.fn();
    const mockCtx = {
      save: vi.fn(),
      restore: vi.fn(),
      beginPath: vi.fn(),
      moveTo: vi.fn(),
      lineTo: vi.fn(),
      stroke,
      strokeRect,
      fillRect,
      fillText,
      measureText: (text: string) => ({ width: text.length * 8 }) as TextMetrics,
      strokeStyle: "",
      fillStyle: "",
      lineWidth: 1,
      lineCap: "butt" as CanvasLineCap,
      lineJoin: "miter" as CanvasLineJoin,
      font: "",
      textBaseline: "alphabetic" as CanvasTextBaseline,
    };

    renderAnnotationsToContext(mockCtx, 1200, 800, [
      { kind: "rectangle", x1: 0.1, y1: 0.1, x2: 0.5, y2: 0.5, color: "#ef4444" },
      { kind: "arrow", x1: 0.8, y1: 0.2, x2: 0.55, y2: 0.3, color: "#38bdf8" },
      { kind: "text", x: 0.6, y: 0.15, text: "Overflow clip bug", color: "#f59e0b" },
    ]);

    expect(strokeRect).toHaveBeenCalledTimes(2); // rectangle + text pill border
    expect(stroke).toHaveBeenCalledTimes(1); // arrow shaft + wings
    expect(fillRect).toHaveBeenCalledTimes(1); // text pill background
    expect(fillText).toHaveBeenCalledWith(
      "Overflow clip bug",
      expect.any(Number),
      expect.any(Number),
    );
  });
});
