// SPDX-License-Identifier: AGPL-3.0-or-later

export const DESIGN_ELEMENT_PICKED_MESSAGE_TYPE = "soramux:design-element-picked";
export const DESIGN_MODE_SET_MESSAGE_TYPE = "soramux:design-mode-set";

interface DesignElementBoundingBox {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

interface DesignElementComputedStyles {
  readonly display?: string;
  readonly position?: string;
  readonly color?: string;
  readonly backgroundColor?: string;
  readonly fontSize?: string;
  readonly fontWeight?: string;
  readonly padding?: string;
  readonly margin?: string;
  readonly borderRadius?: string;
  readonly gap?: string;
}

export interface PickedDesignElement {
  readonly selector: string;
  readonly tagName: string;
  readonly id?: string;
  readonly classes: readonly string[];
  readonly textExcerpt?: string;
  readonly role?: string;
  readonly ariaLabel?: string;
  readonly frameworkSource?: string;
  readonly pagePath?: string;
  readonly boundingBox: DesignElementBoundingBox;
  readonly computedStyles: DesignElementComputedStyles;
}

const MAX_SELECTOR_LENGTH = 320;
const MAX_TEXT_EXCERPT_LENGTH = 240;
const MAX_STYLE_VALUE_LENGTH = 96;
const SECRET_VALUE_PATTERN =
  /(?:bearer\s+[a-z0-9._~+/=-]{8,}|sk-[a-z0-9_-]{12,}|password\s*[:=]\s*\S+)/gi;

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function sanitizeText(raw: unknown, maxLength: number): string {
  if (typeof raw !== "string") {
    return "";
  }
  const collapsed = raw.replace(SECRET_VALUE_PATTERN, "[redacted]").replace(/\s+/g, " ").trim();
  if (collapsed.length <= maxLength) {
    return collapsed;
  }
  return `${collapsed.slice(0, maxLength)}…`;
}

function finiteRounded(value: unknown): number | undefined {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    return undefined;
  }
  return Math.round(value);
}

/**
 * Extracts the normalized `http(s)://host:port` origin of an isolated preview tunnel URL.
 */
export function extractPreviewOrigin(localPreviewUrl: string | undefined): string | undefined {
  if (localPreviewUrl === undefined || localPreviewUrl.trim().length === 0) {
    return undefined;
  }
  try {
    const parsed = new URL(localPreviewUrl);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return undefined;
    }
    return parsed.origin;
  } catch {
    return undefined;
  }
}

/**
 * Builds an iframe navigation URL confined strictly to `localPreviewUrl`'s isolated origin,
 * preserving the `__soramux_preview_ticket` query parameter for seamless first-load auth.
 */
export function buildPreviewFrameUrl(localPreviewUrl: string, rawPath: string): string {
  let base: URL;
  try {
    base = new URL(localPreviewUrl);
  } catch {
    return localPreviewUrl;
  }
  const ticket = base.searchParams.get("__soramux_preview_ticket");
  const trimmed = rawPath.trim();
  const normalizedRelative =
    trimmed.length === 0 ? "/" : trimmed.startsWith("/") ? trimmed : `/${trimmed}`;

  let target: URL;
  try {
    target = new URL(normalizedRelative, base.origin);
  } catch {
    target = new URL("/", base.origin);
  }
  // Never allow scheme-relative (`//evil.example`) or cross-origin escapes.
  if (target.origin !== base.origin) {
    target = new URL("/", base.origin);
  }
  if (
    ticket !== null &&
    ticket.length > 0 &&
    !target.searchParams.has("__soramux_preview_ticket")
  ) {
    target.searchParams.set("__soramux_preview_ticket", ticket);
  }
  return target.toString();
}

function parseBoundingBox(raw: unknown): DesignElementBoundingBox | undefined {
  if (!isRecord(raw)) {
    return undefined;
  }
  const x = finiteRounded(raw.x);
  const y = finiteRounded(raw.y);
  const width = finiteRounded(raw.width);
  const height = finiteRounded(raw.height);
  if (x === undefined || y === undefined || width === undefined || height === undefined) {
    return undefined;
  }
  if (width < 0 || height < 0) {
    return undefined;
  }
  return { x, y, width, height };
}

function parseComputedStyles(raw: unknown): DesignElementComputedStyles {
  if (!isRecord(raw)) {
    return {};
  }
  const read = (key: string): string | undefined => {
    const value = sanitizeText(raw[key], MAX_STYLE_VALUE_LENGTH);
    return value.length > 0 ? value : undefined;
  };
  const display = read("display");
  const position = read("position");
  const color = read("color");
  const backgroundColor = read("backgroundColor");
  const fontSize = read("fontSize");
  const fontWeight = read("fontWeight");
  const padding = read("padding");
  const margin = read("margin");
  const borderRadius = read("borderRadius");
  const gap = read("gap");
  return {
    ...(display === undefined ? {} : { display }),
    ...(position === undefined ? {} : { position }),
    ...(color === undefined ? {} : { color }),
    ...(backgroundColor === undefined ? {} : { backgroundColor }),
    ...(fontSize === undefined ? {} : { fontSize }),
    ...(fontWeight === undefined ? {} : { fontWeight }),
    ...(padding === undefined ? {} : { padding }),
    ...(margin === undefined ? {} : { margin }),
    ...(borderRadius === undefined ? {} : { borderRadius }),
    ...(gap === undefined ? {} : { gap }),
  };
}

/**
 * Validates a cross-origin `window.postMessage` event from the sandboxed preview iframe.
 * Rejects any message whose `event.origin` does not match the active preview tunnel origin.
 */
export function parseDesignElementPickedEvent(
  event: Pick<MessageEvent<unknown>, "origin" | "data">,
  expectedPreviewOrigin: string | undefined,
): PickedDesignElement | undefined {
  if (
    expectedPreviewOrigin === undefined ||
    expectedPreviewOrigin.length === 0 ||
    event.origin !== expectedPreviewOrigin
  ) {
    return undefined;
  }
  if (!isRecord(event.data) || event.data.type !== DESIGN_ELEMENT_PICKED_MESSAGE_TYPE) {
    return undefined;
  }
  const raw = event.data.element;
  if (!isRecord(raw)) {
    return undefined;
  }

  const selector = sanitizeText(raw.selector, MAX_SELECTOR_LENGTH);
  const tagName = sanitizeText(raw.tagName, 48).toLowerCase();
  const boundingBox = parseBoundingBox(raw.boundingBox);
  if (selector.length === 0 || !/^[a-z][a-z0-9-]*$/.test(tagName) || boundingBox === undefined) {
    return undefined;
  }

  const classes = Array.isArray(raw.classes)
    ? raw.classes
        .filter((cls): cls is string => typeof cls === "string")
        .map((cls) => sanitizeText(cls, 48))
        .filter((cls) => cls.length > 0)
        .slice(0, 10)
    : [];

  const id = sanitizeText(raw.id, 80);
  const textExcerpt = sanitizeText(raw.textExcerpt, MAX_TEXT_EXCERPT_LENGTH);
  const role = sanitizeText(raw.role, 48);
  const ariaLabel = sanitizeText(raw.ariaLabel, 120);
  const frameworkSource = sanitizeText(raw.frameworkSource, 200);
  const pagePath = sanitizeText(raw.pagePath, 200).replace(
    /([?&])__soramux_preview_ticket=[^&]*/g,
    "$1",
  );

  return {
    selector,
    tagName,
    classes,
    boundingBox,
    computedStyles: parseComputedStyles(raw.computedStyles),
    ...(id.length > 0 ? { id } : {}),
    ...(textExcerpt.length > 0 ? { textExcerpt } : {}),
    ...(role.length > 0 ? { role } : {}),
    ...(ariaLabel.length > 0 ? { ariaLabel } : {}),
    ...(frameworkSource.length > 0 ? { frameworkSource } : {}),
    ...(pagePath.length > 0 && pagePath !== "?" ? { pagePath: pagePath.replace(/[?&]$/, "") } : {}),
  };
}

/**
 * Formats a picked DOM element and optional operator instruction into structured Markdown
 * suitable for `useSessionPromptDispatch` / `postInspectorPrompt`.
 */
export function formatPickedElementPrompt(element: PickedDesignElement, operatorNote = ""): string {
  const lines: string[] = [
    `### Visual Design Target (\`<${element.tagName}>\` · \`${element.selector}\`)`,
    `- **Selector**: \`${element.selector}\``,
    `- **Element**: \`<${element.tagName}>\`${element.classes.length > 0 ? ` (classes: \`${element.classes.join(" ")}\`)` : ""}`,
  ];

  if (element.frameworkSource !== undefined && element.frameworkSource.length > 0) {
    lines.push(`- **Source**: \`${element.frameworkSource}\``);
  }
  if (element.pagePath !== undefined && element.pagePath.length > 0) {
    lines.push(`- **Route**: \`${element.pagePath}\``);
  }
  lines.push(
    `- **Bounding Box**: \`${element.boundingBox.width} × ${element.boundingBox.height} px\` at \`(${element.boundingBox.x}, ${element.boundingBox.y})\``,
  );
  if (element.textExcerpt !== undefined && element.textExcerpt.length > 0) {
    lines.push(`- **Text Excerpt**: "${element.textExcerpt.replace(/"/g, '\\"')}"`);
  }

  const styleEntries: [string, string | undefined][] = [
    ["display", element.computedStyles.display],
    ["position", element.computedStyles.position],
    ["color", element.computedStyles.color],
    ["background-color", element.computedStyles.backgroundColor],
    ["font-size", element.computedStyles.fontSize],
    ["font-weight", element.computedStyles.fontWeight],
    ["padding", element.computedStyles.padding],
    ["margin", element.computedStyles.margin],
    ["border-radius", element.computedStyles.borderRadius],
    ["gap", element.computedStyles.gap],
  ];
  const formattedStyles = styleEntries
    .filter((entry): entry is [string, string] => entry[1] !== undefined && entry[1].length > 0)
    .map(([prop, val]) => `\`${prop}: ${val}\``);
  if (formattedStyles.length > 0) {
    lines.push(`- **Computed Styles**: ${formattedStyles.join(", ")}`);
  }

  const trimmedNote = operatorNote.trim();
  if (trimmedNote.length > 0) {
    lines.push("", `**Requested change**: ${trimmedNote}`);
  }
  return lines.join("\n");
}
