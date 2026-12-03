// SPDX-License-Identifier: AGPL-3.0-or-later

import { AgentProvider } from "@soramux/proto-ts";
import type { ReactElement } from "react";
import AntigravityIcon from "~icons/material-symbols/antigravity";
import ClaudeIcon from "~icons/simple-icons/claude";
import ClineIcon from "~icons/simple-icons/cline";
import CodexIcon from "~icons/ri/openai-fill";
import CursorIcon from "~icons/simple-icons/cursor";
import GooseIcon from "~icons/thesvg/goose-codename";
import OpenCodeIcon from "~icons/simple-icons/opencode";
import TerminalIcon from "~icons/lucide/terminal";
import { cn } from "./ui/cn";

export interface AgentLogoProps {
  readonly providerId?: string | undefined;
  readonly provider?: AgentProvider | undefined;
  readonly className?: string | undefined;
}

function renderById(id: string, cls: string): ReactElement | undefined {
  switch (id) {
    case "claude_code":
      return <ClaudeIcon className={cls} aria-hidden="true" />;
    case "codex":
      return <CodexIcon className={cls} aria-hidden="true" />;
    case "antigravity":
      return <AntigravityIcon className={cls} aria-hidden="true" />;
    case "opencode":
      return <OpenCodeIcon className={cls} aria-hidden="true" />;
    case "cursor":
      return <CursorIcon className={cls} aria-hidden="true" />;
    case "cline":
      return <ClineIcon className={cls} aria-hidden="true" />;
    case "goose":
      return <GooseIcon className={cls} aria-hidden="true" />;
    case "terminal":
      return <TerminalIcon className={cls} aria-hidden="true" />;
    default:
      return undefined;
  }
}

/**
 * Monochrome brand/provider icon resolved from canonical `providerId` first
 * (handling registry and terminal entries) and `AgentProvider` as fallback.
 */
export function AgentLogo({ providerId, provider, className }: AgentLogoProps) {
  const cls = cn("size-3.5 shrink-0", className);

  if (providerId !== undefined && providerId.length > 0) {
    const normalized = providerId.startsWith("registry:")
      ? providerId.slice("registry:".length)
      : providerId;
    const matched = renderById(normalized, cls);
    if (matched !== undefined) {
      return matched;
    }
  }

  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return <ClaudeIcon className={cls} aria-hidden="true" />;
    case AgentProvider.CODEX:
      return <CodexIcon className={cls} aria-hidden="true" />;
    case AgentProvider.ANTIGRAVITY:
      return <AntigravityIcon className={cls} aria-hidden="true" />;
    case AgentProvider.OPENCODE:
      return <OpenCodeIcon className={cls} aria-hidden="true" />;
    case AgentProvider.CURSOR:
      return <CursorIcon className={cls} aria-hidden="true" />;
    default:
      return <TerminalIcon className={cls} aria-hidden="true" />;
  }
}
