// SPDX-License-Identifier: AGPL-3.0-or-later

import { FitAddon } from "@xterm/addon-fit";
import { Terminal, type ITheme } from "@xterm/xterm";
import { useCallback, useEffect, useRef, useState } from "react";
import { PtyAttachRole, PtyKind, type Session } from "@soramux/proto-ts";
import ArrowDown from "~icons/solar/arrow-down-linear";
import ArrowUp from "~icons/solar/arrow-up-linear";
import CloseIcon from "~icons/solar/close-linear";
import SearchIcon from "~icons/solar/magnifer-linear";
import { getActiveClusterId, subscribeActiveCluster } from "../../api/cluster-selection";
import {
  PtyClient,
  createClientId,
  sessionClusterId,
  type PtyControlInfo,
} from "../../api/pty-client";
import { cn } from "../../components/ui/cn";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";

type PtyStatus = "connecting" | "connected" | "closed";

interface BufferMatch {
  readonly row: number;
  readonly col: number;
  readonly length: number;
}

const PATH_LINE_PATTERN = /(?:^|[\s"'`(])((?:[\w.-]+\/)+[\w.-]+\.[A-Za-z0-9]+:\d+(?::\d+)?)/;

function extractPathLineReference(selection: string): string | undefined {
  const trimmed = selection.trim();
  if (trimmed.length === 0 || trimmed.length > 512) {
    return undefined;
  }
  const match = PATH_LINE_PATTERN.exec(trimmed);
  return match?.[1];
}

function findTerminalMatches(terminal: Terminal, query: string): BufferMatch[] {
  const needle = query.toLowerCase();
  if (needle.length === 0) {
    return [];
  }
  const buffer = terminal.buffer.active;
  const matches: BufferMatch[] = [];
  for (let row = 0; row < buffer.length; row += 1) {
    const line = buffer.getLine(row);
    if (line === undefined) {
      continue;
    }
    const text = line.translateToString(true);
    const lower = text.toLowerCase();
    let fromIndex = 0;
    while (fromIndex <= lower.length - needle.length) {
      const col = lower.indexOf(needle, fromIndex);
      if (col === -1) {
        break;
      }
      matches.push({ row, col, length: query.length });
      fromIndex = col + Math.max(1, needle.length);
      if (matches.length >= 1000) {
        return matches;
      }
    }
  }
  return matches;
}

function cssValue(styles: CSSStyleDeclaration, name: string, fallback: string): string {
  const value = styles.getPropertyValue(name).trim();
  return value.length > 0 ? value : fallback;
}

function terminalTheme(): ITheme {
  const styles = getComputedStyle(document.documentElement);
  const background = cssValue(styles, "--terminal-background", "#050506");
  const ok = cssValue(styles, "--ok", "#7FBF9E");
  const warn = cssValue(styles, "--warn", "#D6B36E");
  const err = cssValue(styles, "--err", "#E0867D");
  return {
    background,
    foreground: cssValue(styles, "--terminal-foreground", "#D4D4D8"),
    cursor: cssValue(styles, "--tx2", "#A1A1AA"),
    cursorAccent: background,
    selectionBackground: cssValue(styles, "--s4", "#3F3F46"),
    black: cssValue(styles, "--s1", "#18181B"),
    red: err,
    green: ok,
    yellow: warn,
    white: cssValue(styles, "--tx", "#F4F4F5"),
    brightBlack: cssValue(styles, "--s3", "#27272A"),
    brightRed: err,
    brightGreen: ok,
    brightYellow: warn,
    brightWhite: cssValue(styles, "--tx", "#F4F4F5"),
  };
}

function statusLabel(status: PtyStatus): string {
  switch (status) {
    case "connecting":
      return m.terminal_status_connecting();
    case "connected":
      return m.terminal_status_connected();
    case "closed":
      return m.terminal_status_disconnected();
  }
}

function statusTone(
  status: PtyStatus,
  exitCode: number | undefined,
): { readonly dot: string; readonly text: string; readonly pulse: boolean } {
  if (exitCode !== undefined) {
    return { dot: "bg-err", text: "text-err", pulse: false };
  }
  switch (status) {
    case "connected":
      return { dot: "bg-ok", text: "text-ok", pulse: false };
    case "connecting":
      return { dot: "bg-warn", text: "text-warn", pulse: true };
    case "closed":
      return { dot: "bg-status-idle", text: "text-tx2", pulse: false };
  }
}

function hasLayoutSpace(container: HTMLElement): boolean {
  return container.clientWidth > 0 && container.clientHeight > 0;
}

/**
 * xterm panel for a session's operator shell PTY. `ptyKind` defaults to
 * `PTY_KIND_TERMINAL`; only legacy `AGENT_TRANSPORT_PTY` sessions render their
 * agent TUI with `PTY_KIND_AGENT`.
 */
export function PtyTerminalPanel({
  session,
  ptyKind = PtyKind.TERMINAL,
}: {
  readonly session: Session;
  readonly ptyKind?: PtyKind;
}) {
  const wrapperRef = useRef<HTMLDivElement>(null);
  const containerRef = useRef<HTMLDivElement>(null);
  const terminalRef = useRef<Terminal | undefined>(undefined);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const [status, setStatus] = useState<PtyStatus>("connecting");
  const [exitCode, setExitCode] = useState<number | undefined>(undefined);
  const [error, setError] = useState<string | undefined>(undefined);
  const [size, setSize] = useState<{ readonly cols: number; readonly rows: number } | undefined>(
    undefined,
  );
  const [control, setControl] = useState<PtyControlInfo | undefined>(undefined);
  const [searchOpen, setSearchOpen] = useState(false);
  const [searchQuery, setSearchQuery] = useState("");
  const [matchCount, setMatchCount] = useState(0);
  const [activeMatchIndex, setActiveMatchIndex] = useState(0);
  const [selectedPathRef, setSelectedPathRef] = useState<string | undefined>(undefined);
  const clientRef = useRef<PtyClient | undefined>(undefined);
  const clientIdRef = useRef<string>(createClientId("pty-window"));

  const claimControl = useCallback(() => {
    const client = clientRef.current;
    if (client !== undefined) {
      client.claimControl();
    }
  }, []);

  const jumpToMatch = useCallback((query: string, direction: 0 | 1 | -1) => {
    const terminal = terminalRef.current;
    if (terminal === undefined || query.length === 0) {
      setMatchCount(0);
      setActiveMatchIndex(0);
      terminal?.clearSelection();
      return;
    }
    const matches = findTerminalMatches(terminal, query);
    setMatchCount(matches.length);
    if (matches.length === 0) {
      setActiveMatchIndex(0);
      terminal.clearSelection();
      return;
    }
    setActiveMatchIndex((prev) => {
      const next =
        direction === 0 ? matches.length - 1 : (prev + direction + matches.length) % matches.length;
      const target = matches[next];
      if (target !== undefined) {
        terminal.scrollToLine(Math.max(0, target.row - Math.floor(terminal.rows / 2)));
        terminal.select(target.col, target.row, target.length);
      }
      return next;
    });
  }, []);

  useEffect(() => {
    const container = containerRef.current;
    if (container === null) {
      return;
    }
    const styles = getComputedStyle(document.documentElement);
    const terminal = new Terminal({
      cursorBlink: true,
      fontFamily:
        styles.getPropertyValue("--font-mono").trim() ||
        "Geist Mono Variable, ui-monospace, monospace",
      fontSize: 12.5,
      lineHeight: 1.6,
      scrollback: 10_000,
      theme: terminalTheme(),
    });
    terminalRef.current = terminal;
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(container);
    if (hasLayoutSpace(container)) {
      fit.fit();
    }
    setSize({ cols: terminal.cols, rows: terminal.rows });
    let connectedBefore = false;

    const client = new PtyClient({
      sessionId: session.sessionId,
      clusterId: () => sessionClusterId(session.clusterId, getActiveClusterId()),
      ptyKind,
      role: PtyAttachRole.CONTROLLER,
      clientId: `${clientIdRef.current}:${session.sessionId}`,
      takeControl: true,
      onControlChange: (info) => setControl(info),
      onOutput: (data) => terminal.write(data),
      onExit: (code) => setExitCode(code),
      onError: (message) => setError(message),
      onStatusChange: (nextStatus) => {
        if (nextStatus === "connecting" && connectedBefore) {
          // A reconnect replays the daemon's scrollback ring into a cleared buffer.
          terminal.reset();
        }
        if (nextStatus === "connected") {
          connectedBefore = true;
          setError(undefined);
        }
        setStatus(nextStatus);
      },
    });
    clientRef.current = client;
    const unsubscribeCluster = subscribeActiveCluster(() => {
      client.switchCluster();
    });
    client.start();
    client.resize(terminal.cols, terminal.rows);

    const dataSubscription = terminal.onData((data) => client.sendStdin(data));
    const selectionSubscription = terminal.onSelectionChange(() => {
      setSelectedPathRef(extractPathLineReference(terminal.getSelection()));
    });
    const resizeSubscription = terminal.onResize(({ cols, rows }) => {
      setSize({ cols, rows });
      client.resize(cols, rows);
    });
    const observer = new ResizeObserver(() => {
      // Hidden or collapsed Dockview groups report a 0×0 container; fitting
      // xterm against it collapses the buffer to one column and corrupts the
      // terminal. Skip until the panel has real space again.
      if (!hasLayoutSpace(container)) {
        return;
      }
      fit.fit();
      client.resize(terminal.cols, terminal.rows);
    });
    observer.observe(container);

    return () => {
      dataSubscription.dispose();
      selectionSubscription.dispose();
      resizeSubscription.dispose();
      observer.disconnect();
      unsubscribeCluster();
      clientRef.current = undefined;
      terminalRef.current = undefined;
      client.stop();
      terminal.dispose();
    };
  }, [session.sessionId, session.clusterId, ptyKind]);

  useEffect(() => {
    const container = containerRef.current;
    if (container === null) {
      return;
    }
    const onWindowFocus = () => claimControl();
    container.addEventListener("focusin", claimControl);
    container.addEventListener("pointerdown", claimControl);
    globalThis.window?.addEventListener("focus", onWindowFocus);
    return () => {
      container.removeEventListener("focusin", claimControl);
      container.removeEventListener("pointerdown", claimControl);
      globalThis.window?.removeEventListener("focus", onWindowFocus);
    };
  }, [claimControl]);

  useEffect(() => {
    const wrapper = wrapperRef.current;
    if (wrapper === null) {
      return;
    }
    const onKeyDown = (event: KeyboardEvent) => {
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "f") {
        event.preventDefault();
        setSearchOpen(true);
        requestAnimationFrame(() => searchInputRef.current?.focus());
      }
    };
    wrapper.addEventListener("keydown", onKeyDown);
    return () => wrapper.removeEventListener("keydown", onKeyDown);
  }, []);

  const tone = statusTone(status, exitCode);
  const providerId = session.providerId.trim();
  const viewOnly = control !== undefined && control.isController === false;
  return (
    <div
      ref={wrapperRef}
      className="flex h-full min-h-0 w-full flex-1 flex-col overflow-hidden bg-terminal-background"
    >
      <div className="flex h-8 shrink-0 items-center gap-2 px-3">
        <span
          className={cn(
            "inline-flex shrink-0 items-center gap-2 text-[12px] leading-4 font-medium",
            tone.text,
          )}
        >
          <span
            className={cn("size-1.5", tone.dot, tone.pulse && "pulse-dot")}
            aria-hidden="true"
          />
          {exitCode === undefined
            ? statusLabel(status)
            : m.terminal_exited_code({ code: exitCode })}
        </span>
        <span className="min-w-0 truncate font-mono text-[12px] text-tx3">
          {ptyKind === PtyKind.AGENT ? "agent" : "pty"}
          {providerId.length > 0 ? ` · ${providerId}` : ""}
          {size === undefined ? "" : ` · ${size.cols}×${size.rows}`}
        </span>
        {selectedPathRef !== undefined ? (
          <button
            type="button"
            onClick={() => {
              void globalThis.navigator?.clipboard?.writeText(selectedPathRef);
              setSelectedPathRef(undefined);
            }}
            className="inline-flex h-[22px] shrink-0 items-center bg-s2 px-2 font-mono text-[11px] text-ac hover:bg-s3"
          >
            {m.spec01_terminal_copy_ref({ ref: selectedPathRef })}
          </button>
        ) : null}
        <div className="ml-auto flex shrink-0 items-center gap-1.5">
          {viewOnly ? (
            <button
              type="button"
              onClick={claimControl}
              className="inline-flex h-[22px] shrink-0 items-center gap-1.5 bg-s2 px-2 text-[11px] font-medium text-tx2 transition-colors hover:bg-s3 hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
            >
              <span className="size-1.5 shrink-0 bg-warn" aria-hidden="true" />
              {m.terminal_view_only_take_control()}
            </button>
          ) : null}
          <button
            type="button"
            aria-label={m.spec01_terminal_find_placeholder()}
            onClick={() => {
              setSearchOpen((open) => {
                const next = !open;
                if (next) {
                  requestAnimationFrame(() => searchInputRef.current?.focus());
                } else {
                  terminalRef.current?.clearSelection();
                }
                return next;
              });
            }}
            className={cn(
              "inline-flex size-6 items-center justify-center text-tx3 hover:bg-s2 hover:text-foreground",
              searchOpen && "bg-s2 text-foreground",
            )}
          >
            <SearchIcon className="size-3.5" />
          </button>
        </div>
      </div>
      {searchOpen ? (
        <div className="flex shrink-0 items-center gap-1.5 bg-s2 px-3 py-1">
          <Input
            ref={searchInputRef}
            value={searchQuery}
            onChange={(event) => {
              const nextQuery = event.target.value;
              setSearchQuery(nextQuery);
              jumpToMatch(nextQuery, 0);
            }}
            onKeyDown={(event) => {
              if (event.key === "Enter") {
                event.preventDefault();
                jumpToMatch(searchQuery, event.shiftKey ? -1 : 1);
              } else if (event.key === "Escape") {
                event.preventDefault();
                setSearchOpen(false);
                terminalRef.current?.clearSelection();
                terminalRef.current?.focus();
              }
            }}
            placeholder={m.spec01_terminal_find_placeholder()}
            className="h-6 max-w-60 bg-s1 font-mono text-xs"
          />
          <span className="font-mono text-[11px] text-tx3 tabular-nums">
            {searchQuery.length === 0
              ? ""
              : matchCount === 0
                ? m.spec01_terminal_no_matches()
                : m.spec01_terminal_matches({
                    current: activeMatchIndex + 1,
                    total: matchCount,
                  })}
          </span>
          <button
            type="button"
            disabled={matchCount === 0}
            onClick={() => jumpToMatch(searchQuery, -1)}
            className="inline-flex size-5 items-center justify-center text-tx2 hover:text-foreground disabled:opacity-40"
          >
            <ArrowUp className="size-3" />
          </button>
          <button
            type="button"
            disabled={matchCount === 0}
            onClick={() => jumpToMatch(searchQuery, 1)}
            className="inline-flex size-5 items-center justify-center text-tx2 hover:text-foreground disabled:opacity-40"
          >
            <ArrowDown className="size-3" />
          </button>
          <button
            type="button"
            onClick={() => {
              setSearchOpen(false);
              terminalRef.current?.clearSelection();
              terminalRef.current?.focus();
            }}
            className="inline-flex size-5 items-center justify-center text-tx3 hover:text-foreground"
          >
            <CloseIcon className="size-3" />
          </button>
        </div>
      ) : null}
      {error ? (
        <div
          role="alert"
          className="flex items-center gap-2 bg-s2 px-3 py-1.5 text-[12px] text-err"
        >
          <span className="min-w-0 flex-1 truncate">{error}</span>
        </div>
      ) : null}
      <div className="flex min-h-0 flex-1 flex-col overflow-hidden bg-terminal-background p-4">
        <div ref={containerRef} className="h-full min-h-0 w-full flex-1" />
      </div>
      {exitCode !== undefined ? (
        <div className="flex shrink-0 items-center gap-3 bg-side px-3 py-2.5">
          <span className="min-w-0 flex-1 text-[13px] leading-5 text-tx2">
            {m.terminal_exited_hint()}
          </span>
        </div>
      ) : null}
    </div>
  );
}
