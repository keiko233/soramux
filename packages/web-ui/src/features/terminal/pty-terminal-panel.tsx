// SPDX-License-Identifier: AGPL-3.0-or-later

import { FitAddon } from "@xterm/addon-fit";
import { Terminal } from "@xterm/xterm";
import { useEffect, useRef, useState } from "react";
import { PtyKind, type Session } from "@soramux/proto-ts";
import { getActiveClusterId, subscribeActiveCluster } from "../../api/cluster-selection";
import { PtyClient, sessionClusterId } from "../../api/pty-client";
import { StatusDot } from "../../components/ui/status-dot";
import { m } from "../../paraglide/messages.js";

type PtyStatus = "connecting" | "connected" | "closed";

function terminalTheme(): { background?: string; foreground?: string } {
  const styles = getComputedStyle(document.documentElement);
  const background = styles.getPropertyValue("--color-terminal-background").trim();
  const foreground = styles.getPropertyValue("--color-terminal-foreground").trim();
  return {
    ...(background.length > 0 ? { background } : {}),
    ...(foreground.length > 0 ? { foreground } : {}),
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
  const containerRef = useRef<HTMLDivElement>(null);
  const [status, setStatus] = useState<PtyStatus>("connecting");
  const [exitCode, setExitCode] = useState<number | undefined>(undefined);
  const [error, setError] = useState<string | undefined>(undefined);

  useEffect(() => {
    const container = containerRef.current;
    if (container === null) {
      return;
    }
    const styles = getComputedStyle(document.documentElement);
    const fontSize = Number.parseFloat(styles.getPropertyValue("--font-size-base")) || 12;
    const terminal = new Terminal({
      cursorBlink: true,
      fontFamily:
        styles.getPropertyValue("--font-mono").trim() ||
        "Geist Mono Variable, ui-monospace, monospace",
      fontSize: Number.isFinite(fontSize) ? fontSize : 12,
      lineHeight: 1.2,
      scrollback: 10_000,
      theme: terminalTheme(),
    });
    const fit = new FitAddon();
    terminal.loadAddon(fit);
    terminal.open(container);
    fit.fit();
    let connectedBefore = false;

    const client = new PtyClient({
      sessionId: session.sessionId,
      clusterId: () => sessionClusterId(session.clusterId, getActiveClusterId()),
      ptyKind,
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
    const unsubscribeCluster = subscribeActiveCluster(() => {
      client.switchCluster();
    });
    client.start();
    client.resize(terminal.cols, terminal.rows);

    const dataSubscription = terminal.onData((data) => client.sendStdin(data));
    const resizeSubscription = terminal.onResize(({ cols, rows }) => client.resize(cols, rows));
    const observer = new ResizeObserver(() => {
      fit.fit();
      client.resize(terminal.cols, terminal.rows);
    });
    observer.observe(container);

    return () => {
      dataSubscription.dispose();
      resizeSubscription.dispose();
      observer.disconnect();
      unsubscribeCluster();
      client.stop();
      terminal.dispose();
    };
  }, [session.sessionId, session.clusterId, ptyKind]);

  return (
    <div className="flex h-full min-h-0 flex-col">
      <div className="flex items-center justify-between gap-2 border-b border-border px-3 py-2">
        <div className="flex items-center gap-2 text-xs text-muted-foreground">
          <StatusDot
            tone={status === "connected" ? "running" : "idle"}
            label={statusLabel(status)}
          />
          <span>{statusLabel(status)}</span>
        </div>
        {exitCode !== undefined ? (
          <span className="text-[10px] text-muted-foreground">
            {m.terminal_exited_code({ code: exitCode })}
          </span>
        ) : null}
      </div>
      {error ? (
        <p className="border-b border-border bg-destructive/10 px-3 py-1.5 text-[10px] text-destructive">
          {error}
        </p>
      ) : null}
      {exitCode !== undefined ? (
        <p className="border-b border-border bg-muted px-3 py-1.5 text-[10px] text-warning">
          {m.terminal_exited_hint()}
        </p>
      ) : null}
      <div ref={containerRef} className="min-h-0 flex-1 bg-terminal-background p-2" />
    </div>
  );
}
