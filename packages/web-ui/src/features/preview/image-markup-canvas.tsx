// SPDX-License-Identifier: AGPL-3.0-or-later

import { useCallback, useEffect, useRef, useState } from "react";
import ArrowUpRight from "~icons/solar/arrow-right-up-linear";
import Check from "~icons/solar/check-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import RectangleIcon from "~icons/solar/maximize-square-minimalistic-linear";
import TextIcon from "~icons/solar/text-field-linear";
import TrashIcon from "~icons/solar/trash-bin-trash-linear";
import UndoIcon from "~icons/solar/undo-left-linear";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";

export type MarkupTool = "rectangle" | "arrow" | "text";

export type MarkupAnnotation =
  | {
      readonly kind: "rectangle";
      readonly x1: number;
      readonly y1: number;
      readonly x2: number;
      readonly y2: number;
      readonly color: string;
    }
  | {
      readonly kind: "arrow";
      readonly x1: number;
      readonly y1: number;
      readonly x2: number;
      readonly y2: number;
      readonly color: string;
    }
  | {
      readonly kind: "text";
      readonly x: number;
      readonly y: number;
      readonly text: string;
      readonly color: string;
    };

interface AnnotatedImagePayload {
  readonly name: string;
  readonly mimeType: "image/png";
  readonly data: Uint8Array;
}

const MARKUP_COLORS: readonly string[] = ["#ef4444", "#f59e0b", "#38bdf8", "#22c55e"];
const MIN_SHAPE_SPAN = 0.008;

export function clampUnit(value: number): number {
  if (!Number.isFinite(value)) {
    return 0;
  }
  return Math.min(1, Math.max(0, value));
}

export function normalizeRectBounds(
  coords: {
    readonly x1: number;
    readonly y1: number;
    readonly x2: number;
    readonly y2: number;
  },
  width: number,
  height: number,
): { readonly x: number; readonly y: number; readonly width: number; readonly height: number } {
  const left = clampUnit(Math.min(coords.x1, coords.x2)) * width;
  const top = clampUnit(Math.min(coords.y1, coords.y2)) * height;
  const right = clampUnit(Math.max(coords.x1, coords.x2)) * width;
  const bottom = clampUnit(Math.max(coords.y1, coords.y2)) * height;
  return {
    x: left,
    y: top,
    width: Math.max(0, right - left),
    height: Math.max(0, bottom - top),
  };
}

export function computeArrowHeadPoints(
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  headLength: number,
): readonly [
  { readonly x: number; readonly y: number },
  { readonly x: number; readonly y: number },
] {
  const angle = Math.atan2(y2 - y1, x2 - x1);
  const spread = Math.PI / 6;
  return [
    {
      x: x2 - headLength * Math.cos(angle - spread),
      y: y2 - headLength * Math.sin(angle - spread),
    },
    {
      x: x2 - headLength * Math.cos(angle + spread),
      y: y2 - headLength * Math.sin(angle + spread),
    },
  ];
}

export function appendAnnotation(
  history: readonly MarkupAnnotation[],
  candidate: MarkupAnnotation,
): readonly MarkupAnnotation[] {
  if (candidate.kind === "text") {
    const trimmed = candidate.text.trim();
    if (trimmed.length === 0) {
      return history;
    }
    return [
      ...history,
      {
        ...candidate,
        x: clampUnit(candidate.x),
        y: clampUnit(candidate.y),
        text: trimmed.slice(0, 120),
      },
    ];
  }
  const dx = Math.abs(clampUnit(candidate.x2) - clampUnit(candidate.x1));
  const dy = Math.abs(clampUnit(candidate.y2) - clampUnit(candidate.y1));
  if (Math.hypot(dx, dy) < MIN_SHAPE_SPAN) {
    return history;
  }
  return [
    ...history,
    {
      ...candidate,
      x1: clampUnit(candidate.x1),
      y1: clampUnit(candidate.y1),
      x2: clampUnit(candidate.x2),
      y2: clampUnit(candidate.y2),
    },
  ];
}

export function undoAnnotation(history: readonly MarkupAnnotation[]): readonly MarkupAnnotation[] {
  if (history.length === 0) {
    return history;
  }
  return history.slice(0, -1);
}

export function deriveAnnotatedFileName(originalName: string): string {
  const trimmed = originalName.trim() || "screenshot.png";
  const dotIndex = trimmed.lastIndexOf(".");
  const stem = dotIndex > 0 ? trimmed.slice(0, dotIndex) : trimmed;
  const cleanStem = stem.endsWith("-annotated") ? stem : `${stem}-annotated`;
  return `${cleanStem}.png`;
}

export function renderAnnotationsToContext(
  ctx: Pick<
    CanvasRenderingContext2D,
    | "save"
    | "restore"
    | "beginPath"
    | "moveTo"
    | "lineTo"
    | "stroke"
    | "strokeRect"
    | "fillRect"
    | "fillText"
    | "measureText"
    | "strokeStyle"
    | "fillStyle"
    | "lineWidth"
    | "lineCap"
    | "lineJoin"
    | "font"
    | "textBaseline"
  >,
  width: number,
  height: number,
  annotations: readonly MarkupAnnotation[],
): void {
  if (width <= 0 || height <= 0) {
    return;
  }
  const scale = Math.max(1, Math.min(width, height) / 520);
  const strokeWidth = Math.max(2, Math.round(3 * scale));
  const headLength = Math.max(10, Math.round(16 * scale));
  const fontSize = Math.max(12, Math.round(15 * scale));

  for (const item of annotations) {
    ctx.save();
    ctx.strokeStyle = item.color;
    ctx.fillStyle = item.color;
    ctx.lineWidth = strokeWidth;
    ctx.lineCap = "round";
    ctx.lineJoin = "round";

    if (item.kind === "rectangle") {
      const rect = normalizeRectBounds(item, width, height);
      ctx.strokeRect(rect.x, rect.y, rect.width, rect.height);
    } else if (item.kind === "arrow") {
      const sx = clampUnit(item.x1) * width;
      const sy = clampUnit(item.y1) * height;
      const ex = clampUnit(item.x2) * width;
      const ey = clampUnit(item.y2) * height;
      const [wingA, wingB] = computeArrowHeadPoints(sx, sy, ex, ey, headLength);

      ctx.beginPath();
      ctx.moveTo(sx, sy);
      ctx.lineTo(ex, ey);
      ctx.moveTo(ex, ey);
      ctx.lineTo(wingA.x, wingA.y);
      ctx.moveTo(ex, ey);
      ctx.lineTo(wingB.x, wingB.y);
      ctx.stroke();
    } else {
      const px = clampUnit(item.x) * width;
      const py = clampUnit(item.y) * height;
      ctx.font = `600 ${fontSize}px ui-sans-serif, system-ui, sans-serif`;
      ctx.textBaseline = "top";
      const padX = Math.round(6 * scale);
      const padY = Math.round(4 * scale);
      const measured = ctx.measureText(item.text).width;
      const boxW = measured + padX * 2;
      const boxH = fontSize + padY * 2;
      const clampedX = Math.min(Math.max(0, px), Math.max(0, width - boxW));
      const clampedY = Math.min(Math.max(0, py), Math.max(0, height - boxH));

      ctx.fillStyle = "rgba(9, 13, 22, 0.88)";
      ctx.fillRect(clampedX, clampedY, boxW, boxH);
      ctx.strokeRect(clampedX, clampedY, boxW, boxH);
      ctx.fillStyle = "#f8fafc";
      ctx.fillText(item.text, clampedX + padX, clampedY + padY);
    }
    ctx.restore();
  }
}

export function ImageMarkupCanvas({
  imageUrl,
  fileName,
  isSaving = false,
  onSaveAnnotatedCopy,
}: {
  readonly imageUrl: string;
  readonly fileName: string;
  readonly isSaving?: boolean;
  readonly onSaveAnnotatedCopy: (payload: AnnotatedImagePayload) => Promise<void> | void;
}) {
  const [tool, setTool] = useState<MarkupTool>("rectangle");
  const [color, setColor] = useState<string>(MARKUP_COLORS[0]!);
  const [calloutText, setCalloutText] = useState("");
  const [annotations, setAnnotations] = useState<readonly MarkupAnnotation[]>([]);
  const [draftShape, setDraftShape] = useState<MarkupAnnotation | undefined>(undefined);
  const [displaySize, setDisplaySize] = useState<{ readonly w: number; readonly h: number }>({
    w: 0,
    h: 0,
  });

  const imgRef = useRef<HTMLImageElement | null>(null);
  const overlayCanvasRef = useRef<HTMLCanvasElement | null>(null);

  const syncCanvasDimensions = useCallback(() => {
    const img = imgRef.current;
    if (img === null) {
      return;
    }
    const rect = img.getBoundingClientRect();
    const w = Math.max(1, Math.round(rect.width));
    const h = Math.max(1, Math.round(rect.height));
    setDisplaySize((prev) => (prev.w === w && prev.h === h ? prev : { w, h }));
  }, []);

  useEffect(() => {
    const onResize = () => syncCanvasDimensions();
    globalThis.window?.addEventListener("resize", onResize);
    return () => {
      globalThis.window?.removeEventListener("resize", onResize);
    };
  }, [syncCanvasDimensions]);

  useEffect(() => {
    const canvas = overlayCanvasRef.current;
    if (canvas === null || displaySize.w <= 0 || displaySize.h <= 0) {
      return;
    }
    canvas.width = displaySize.w;
    canvas.height = displaySize.h;
    const ctx = canvas.getContext("2d");
    if (ctx === null) {
      return;
    }
    ctx.clearRect(0, 0, displaySize.w, displaySize.h);
    const items = draftShape === undefined ? annotations : [...annotations, draftShape];
    renderAnnotationsToContext(ctx, displaySize.w, displaySize.h, items);
  }, [annotations, displaySize, draftShape]);

  const toNormalizedPoint = (
    event: React.PointerEvent<HTMLCanvasElement>,
  ): { readonly x: number; readonly y: number } | undefined => {
    const canvas = overlayCanvasRef.current;
    if (canvas === null) {
      return undefined;
    }
    const rect = canvas.getBoundingClientRect();
    if (rect.width <= 0 || rect.height <= 0) {
      return undefined;
    }
    return {
      x: clampUnit((event.clientX - rect.left) / rect.width),
      y: clampUnit((event.clientY - rect.top) / rect.height),
    };
  };

  const handlePointerDown = (event: React.PointerEvent<HTMLCanvasElement>) => {
    const point = toNormalizedPoint(event);
    if (point === undefined) {
      return;
    }
    if (tool === "text") {
      const label = calloutText.trim() || m.spec03_markup_default_callout();
      setAnnotations((current) =>
        appendAnnotation(current, {
          kind: "text",
          x: point.x,
          y: point.y,
          text: label,
          color,
        }),
      );
      return;
    }
    event.currentTarget.setPointerCapture(event.pointerId);
    setDraftShape({
      kind: tool,
      x1: point.x,
      y1: point.y,
      x2: point.x,
      y2: point.y,
      color,
    });
  };

  const handlePointerMove = (event: React.PointerEvent<HTMLCanvasElement>) => {
    if (draftShape === undefined || draftShape.kind === "text") {
      return;
    }
    const point = toNormalizedPoint(event);
    if (point === undefined) {
      return;
    }
    setDraftShape({
      ...draftShape,
      x2: point.x,
      y2: point.y,
    });
  };

  const handlePointerUp = (event: React.PointerEvent<HTMLCanvasElement>) => {
    if (draftShape === undefined) {
      return;
    }
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    const point = toNormalizedPoint(event);
    const finalized =
      point !== undefined && draftShape.kind !== "text"
        ? { ...draftShape, x2: point.x, y2: point.y }
        : draftShape;
    setAnnotations((current) => appendAnnotation(current, finalized));
    setDraftShape(undefined);
  };

  const handleSave = async () => {
    const img = imgRef.current;
    if (img === null || annotations.length === 0) {
      return;
    }
    const width = img.naturalWidth > 0 ? img.naturalWidth : Math.max(1, displaySize.w);
    const height = img.naturalHeight > 0 ? img.naturalHeight : Math.max(1, displaySize.h);
    const exportCanvas = document.createElement("canvas");
    exportCanvas.width = width;
    exportCanvas.height = height;
    const ctx = exportCanvas.getContext("2d");
    if (ctx === null) {
      return;
    }
    ctx.drawImage(img, 0, 0, width, height);
    renderAnnotationsToContext(ctx, width, height, annotations);

    const blob = await new Promise<Blob | null>((resolve) => {
      exportCanvas.toBlob((result) => resolve(result), "image/png");
    });
    if (blob === null) {
      return;
    }
    const bytes = new Uint8Array(await blob.arrayBuffer());
    await onSaveAnnotatedCopy({
      name: deriveAnnotatedFileName(fileName),
      mimeType: "image/png",
      data: bytes,
    });
  };

  return (
    <div className="flex flex-col gap-2">
      {/* Markup Toolbar */}
      <div className="flex flex-wrap items-center gap-1.5 bg-s2 px-2.5 py-1.5">
        <div className="flex items-center gap-0.5 bg-s1 p-0.5">
          <Button
            type="button"
            variant={tool === "rectangle" ? "default" : "ghost"}
            size="xs"
            aria-pressed={tool === "rectangle"}
            onClick={() => setTool("rectangle")}
            className="gap-1"
          >
            <RectangleIcon className="size-3.5" />
            {m.spec03_markup_rectangle()}
          </Button>
          <Button
            type="button"
            variant={tool === "arrow" ? "default" : "ghost"}
            size="xs"
            aria-pressed={tool === "arrow"}
            onClick={() => setTool("arrow")}
            className="gap-1"
          >
            <ArrowUpRight className="size-3.5" />
            {m.spec03_markup_arrow()}
          </Button>
          <Button
            type="button"
            variant={tool === "text" ? "default" : "ghost"}
            size="xs"
            aria-pressed={tool === "text"}
            onClick={() => setTool("text")}
            className="gap-1"
          >
            <TextIcon className="size-3.5" />
            {m.spec03_markup_text()}
          </Button>
        </div>

        <div className="flex items-center gap-1 px-1">
          {MARKUP_COLORS.map((swatch) => (
            <button
              key={swatch}
              type="button"
              aria-label={swatch}
              onClick={() => setColor(swatch)}
              className={cn(
                "size-4 rounded-full border transition-transform",
                color === swatch ? "scale-110 border-white" : "border-transparent opacity-75",
              )}
              style={{ backgroundColor: swatch }}
            />
          ))}
        </div>

        {tool === "text" ? (
          <Input
            value={calloutText}
            onChange={(event) => setCalloutText(event.target.value)}
            placeholder={m.spec03_markup_text_placeholder()}
            aria-label={m.spec03_markup_text_placeholder()}
            className="h-6 min-w-36 flex-1 px-2 text-xs"
          />
        ) : (
          <div className="flex-1" />
        )}

        <Button
          type="button"
          variant="ghost"
          size="xs"
          disabled={annotations.length === 0 || isSaving}
          onClick={() => setAnnotations((current) => undoAnnotation(current))}
          className="gap-1"
        >
          <UndoIcon className="size-3.5" />
          {m.spec03_markup_undo()}
        </Button>

        <Button
          type="button"
          variant="ghost"
          size="icon-xs"
          aria-label={m.spec03_markup_clear()}
          title={m.spec03_markup_clear()}
          disabled={annotations.length === 0 || isSaving}
          onClick={() => setAnnotations([])}
        >
          <TrashIcon className="size-3.5" />
        </Button>

        <Button
          type="button"
          variant="secondary"
          size="xs"
          disabled={annotations.length === 0 || isSaving}
          onClick={() => void handleSave()}
          className="gap-1"
        >
          {isSaving ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <Check className="size-3.5" />
          )}
          {m.spec03_markup_save_copy()}
        </Button>
      </div>

      {/* Non-destructive <canvas> vector overlay over the base screenshot */}
      <div className="flex max-h-[60vh] items-center justify-center overflow-hidden bg-[#050506]">
        <div className="relative inline-flex max-h-[60vh] max-w-full items-center justify-center">
          <img
            ref={imgRef}
            src={imageUrl}
            alt={fileName}
            onLoad={syncCanvasDimensions}
            className="max-h-[60vh] w-auto max-w-full select-none object-contain"
            draggable={false}
          />
          <canvas
            ref={overlayCanvasRef}
            data-testid="image-markup-overlay-canvas"
            onPointerDown={handlePointerDown}
            onPointerMove={handlePointerMove}
            onPointerUp={handlePointerUp}
            className="absolute inset-0 size-full cursor-crosshair touch-none"
          />
        </div>
      </div>
    </div>
  );
}
