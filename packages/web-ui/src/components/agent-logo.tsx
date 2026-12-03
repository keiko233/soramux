// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import type { ReactElement } from "react";
import AntigravityIcon from "~icons/logos/antigravity";
import ClaudeIcon from "~icons/logos/claude-icon";
import CodexIcon from "~icons/devicon/codex";
import QwenIcon from "~icons/logos/qwen-icon";
import TerminalIcon from "~icons/solar/code-square-linear";
import {
  ClineBrandMark,
  CursorBrandMark,
  GeminiBrandMark,
  GooseBrandMark,
  OpenCodeBrandMark,
} from "./brand-marks/agent-brand-marks";
import { cn } from "./ui/cn";

export interface AgentLogoProps {
  readonly providerId?: string | undefined;
  readonly provider?: AgentProvider | undefined;
  readonly className?: string | undefined;
}

export type AgentMark =
  | "antigravity"
  | "claude"
  | "cline"
  | "codex"
  | "cursor"
  | "gemini"
  | "goose"
  | "opencode"
  | "qwen"
  | "terminal"
  | "unknown";

/**
 * Resolve the brand mark from canonical `providerId` first (handling registry,
 * custom and terminal entries) and `AgentProvider` as fallback.
 */
export function resolveAgentMark(providerId?: string, provider?: AgentProvider): AgentMark {
  if (providerId !== undefined && providerId.length > 0) {
    const normalized = providerId
      .toLowerCase()
      .replace(/^registry:/, "")
      .replace(/^custom:/, "");
    if (normalized === "terminal") return "terminal";
    if (normalized.includes("claude")) return "claude";
    if (normalized.includes("codex") || normalized.includes("openai")) return "codex";
    if (normalized.includes("opencode")) return "opencode";
    if (normalized.includes("qwen")) return "qwen";
    if (normalized.includes("gemini")) return "gemini";
    if (normalized.includes("antigravity") || normalized === "agy") return "antigravity";
    if (normalized.includes("cursor")) return "cursor";
    if (normalized.includes("cline")) return "cline";
    if (normalized.includes("goose")) return "goose";
  }

  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "claude";
    case AgentProvider.CODEX:
      return "codex";
    case AgentProvider.ANTIGRAVITY:
      return "antigravity";
    case AgentProvider.OPENCODE:
      return "opencode";
    case AgentProvider.CURSOR:
      return "cursor";
    default:
      return "unknown";
  }
}

function agentInitial(providerId?: string): string {
  const normalized = (providerId ?? "").replace(/^(?:registry|custom):/i, "");
  const match = /[a-z0-9]/i.exec(normalized);
  return match?.[0].toUpperCase() ?? "?";
}

function renderMark(mark: AgentMark, providerId?: string): ReactElement {
  const iconClassName = "size-full";

  switch (mark) {
    case "claude":
      return <ClaudeIcon className={iconClassName} aria-hidden="true" />;
    case "codex":
      return <CodexIcon className={iconClassName} aria-hidden="true" />;
    case "opencode":
      return <OpenCodeBrandMark className={iconClassName} />;
    case "qwen":
      return <QwenIcon className={iconClassName} aria-hidden="true" />;
    case "gemini":
      return <GeminiBrandMark className={iconClassName} />;
    case "antigravity":
      return <AntigravityIcon className={iconClassName} aria-hidden="true" />;
    case "cursor":
      return <CursorBrandMark className={iconClassName} />;
    case "cline":
      return <ClineBrandMark className={iconClassName} />;
    case "goose":
      return <GooseBrandMark className={iconClassName} />;
    case "terminal":
      return <TerminalIcon className={iconClassName} aria-hidden="true" />;
    case "unknown":
      return (
        <span className="flex size-full items-center justify-center bg-muted text-[10px] leading-none font-semibold text-muted-foreground">
          {agentInitial(providerId)}
        </span>
      );
  }
}

/**
 * Full-colour brand mark resolved from canonical `providerId` first (handling
 * registry and terminal entries) and `AgentProvider` as fallback. Unknown and
 * custom agents get the square letter tile used by the design.
 */
export function AgentLogo({ providerId, provider, className }: AgentLogoProps) {
  const mark = resolveAgentMark(providerId, provider);
  return (
    <span
      className={cn(
        "inline-flex size-4 shrink-0 items-center justify-center overflow-hidden",
        className,
      )}
      data-agent-mark={mark}
      aria-hidden="true"
    >
      {renderMark(mark, providerId)}
    </span>
  );
}
