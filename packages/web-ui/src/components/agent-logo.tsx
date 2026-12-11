// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import type { ReactElement } from "react";
import AntigravityIcon from "~icons/logos/antigravity";
import ClaudeIcon from "~icons/logos/claude-icon";
import CodexIcon from "~icons/devicon/codex";
import QwenIcon from "~icons/logos/qwen-icon";
import TerminalIcon from "~icons/solar/code-square-linear";
import {
  AiderBrandMark,
  AmpBrandMark,
  AuggieBrandMark,
  ClineBrandMark,
  CrushBrandMark,
  CursorBrandMark,
  DroidBrandMark,
  GeminiBrandMark,
  GooseBrandMark,
  KiloCodeBrandMark,
  KimiBrandMark,
  OpenCodeBrandMark,
  OpenHandsBrandMark,
  PlandexBrandMark,
  RooCodeBrandMark,
  ZedBrandMark,
} from "./brand-marks/agent-brand-marks";
import { cn } from "./ui/cn";

export interface AgentLogoProps {
  readonly providerId?: string | undefined;
  readonly provider?: AgentProvider | undefined;
  readonly className?: string | undefined;
}

export type AgentMark =
  | "aider"
  | "amp"
  | "antigravity"
  | "auggie"
  | "claude"
  | "cline"
  | "codex"
  | "crush"
  | "cursor"
  | "droid"
  | "gemini"
  | "goose"
  | "kilo_code"
  | "kimi"
  | "opencode"
  | "openhands"
  | "plandex"
  | "qwen"
  | "roo_code"
  | "terminal"
  | "unknown"
  | "zed";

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
    if (normalized.includes("openhands")) return "openhands";
    if (normalized.includes("qwen")) return "qwen";
    if (normalized.includes("kimi")) return "kimi";
    if (normalized.includes("gemini")) return "gemini";
    if (normalized.includes("antigravity") || normalized === "agy") return "antigravity";
    if (normalized.includes("cursor")) return "cursor";
    if (normalized.includes("cline")) return "cline";
    if (normalized.includes("goose")) return "goose";
    if (normalized.includes("aider")) return "aider";
    if (normalized.includes("roo_code") || normalized.includes("roo-code") || normalized === "roo")
      return "roo_code";
    if (
      normalized.includes("kilo_code") ||
      normalized.includes("kilo-code") ||
      normalized.includes("kilocode")
    )
      return "kilo_code";
    if (normalized.includes("crush")) return "crush";
    if (normalized === "amp" || normalized.startsWith("amp_") || normalized.startsWith("amp-"))
      return "amp";
    if (normalized.includes("droid") || normalized.includes("factory")) return "droid";
    if (normalized.includes("auggie") || normalized.includes("augment")) return "auggie";
    if (normalized === "zed" || normalized.startsWith("zed_") || normalized.startsWith("zed-"))
      return "zed";
    if (normalized.includes("plandex")) return "plandex";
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
    case "aider":
      return <AiderBrandMark className={iconClassName} />;
    case "roo_code":
      return <RooCodeBrandMark className={iconClassName} />;
    case "kilo_code":
      return <KiloCodeBrandMark className={iconClassName} />;
    case "crush":
      return <CrushBrandMark className={iconClassName} />;
    case "kimi":
      return <KimiBrandMark className={iconClassName} />;
    case "amp":
      return <AmpBrandMark className={iconClassName} />;
    case "droid":
      return <DroidBrandMark className={iconClassName} />;
    case "auggie":
      return <AuggieBrandMark className={iconClassName} />;
    case "openhands":
      return <OpenHandsBrandMark className={iconClassName} />;
    case "zed":
      return <ZedBrandMark className={iconClassName} />;
    case "plandex":
      return <PlandexBrandMark className={iconClassName} />;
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
