// SPDX-License-Identifier: AGPL-3.0-or-later

import type { PreviewEndpoint } from "@soramux/proto-ts";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import Check from "~icons/solar/check-linear";
import CloseIcon from "~icons/solar/close-linear";
import CopyIcon from "~icons/solar/copy-linear";
import CursorIcon from "~icons/solar/cursor-square-linear";
import ExternalLink from "~icons/solar/square-arrow-right-up-linear";
import MonitorIcon from "~icons/solar/monitor-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import SendIcon from "~icons/solar/plain-linear";
import SmartphoneIcon from "~icons/solar/smartphone-linear";
import TabletIcon from "~icons/solar/tablet-linear";
import WindowIcon from "~icons/solar/window-frame-linear";
import { describeConnectError } from "../../api/errors";
import {
  invalidatePreviewEndpoints,
  useClosePreviewTunnel,
  useOpenPreviewTunnel,
  usePreviewEndpoints,
} from "../../api/preview";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import { cn } from "../../components/ui/cn";
import { EmptyState } from "../../components/ui/empty-state";
import { Input } from "../../components/ui/input";
import { m } from "../../paraglide/messages.js";
import { postInspectorPrompt, useWindowEvents } from "../../platform/use-window-lifecycle";
import { useSessionPromptDispatch } from "../inspector/session-prompt-bridge";
import {
  DESIGN_MODE_SET_MESSAGE_TYPE,
  buildPreviewFrameUrl,
  extractPreviewOrigin,
  formatPickedElementPrompt,
  parseDesignElementPickedEvent,
  type PickedDesignElement,
} from "./design-mode-bridge";

type ViewportPreset = "desktop" | "tablet" | "mobile";

const VIEWPORT_WIDTH_CLASS: Record<ViewportPreset, string> = {
  desktop: "w-full",
  tablet: "w-[768px] max-w-full",
  mobile: "w-[390px] max-w-full",
};

function parseValidPort(raw: string): number | undefined {
  const trimmed = raw.trim();
  if (!/^\d{1,5}$/.test(trimmed)) {
    return undefined;
  }
  const parsed = Number.parseInt(trimmed, 10);
  if (!Number.isInteger(parsed) || parsed < 1 || parsed > 65_535) {
    return undefined;
  }
  return parsed;
}

interface PreviewPanelProps {
  readonly sessionId: string;
  readonly initialUrl?: string | undefined;
}

/**
 * Isolated-origin Live Preview Dock panel with automatic dev-server port chips,
 * manual port tunneling, responsive viewport presets, and Orca-style Design Mode
 * DOM element picking wired into the active session composer.
 */
export function PreviewPanel({ sessionId, initialUrl }: PreviewPanelProps) {
  const endpointsQuery = usePreviewEndpoints(sessionId);
  const openTunnel = useOpenPreviewTunnel();
  const closeTunnel = useClosePreviewTunnel();
  const promptDispatch = useSessionPromptDispatch();

  const [selectedPort, setSelectedPort] = useState<number | undefined>(undefined);
  const [manualPortInput, setManualPortInput] = useState<string | undefined>(undefined);
  const [portError, setPortError] = useState<string | undefined>(undefined);
  const [routePath, setRoutePath] = useState("/");
  const [appliedPath, setAppliedPath] = useState("/");
  const [viewport, setViewport] = useState<ViewportPreset>("desktop");
  const [reloadNonce, setReloadNonce] = useState(0);
  const [pickedElement, setPickedElement] = useState<PickedDesignElement | undefined>(undefined);
  const [operatorNote, setOperatorNote] = useState("");
  const [copied, setCopied] = useState(false);
  const iframeRef = useRef<HTMLIFrameElement | null>(null);

  useWindowEvents(
    (event) => {
      if (
        event.payload.case === "previewEndpointUpdated" &&
        event.payload.value.sessionId === sessionId
      ) {
        void invalidatePreviewEndpoints(sessionId);
      }
    },
    () => {
      void invalidatePreviewEndpoints(sessionId);
    },
  );

  const endpoints = useMemo<readonly PreviewEndpoint[]>(
    () => endpointsQuery.data?.endpoints ?? [],
    [endpointsQuery.data?.endpoints],
  );

  const activeEndpoint = useMemo<PreviewEndpoint | undefined>(() => {
    if (selectedPort !== undefined) {
      const exact = endpoints.find((ep) => ep.active && ep.targetPort === selectedPort);
      if (exact !== undefined) {
        return exact;
      }
    }
    return endpoints.find((ep) => ep.active);
  }, [endpoints, selectedPort]);

  const portInputValue =
    manualPortInput ?? (activeEndpoint !== undefined ? String(activeEndpoint.targetPort) : "5173");

  const previewOrigin = useMemo(
    () => extractPreviewOrigin(activeEndpoint?.localPreviewUrl),
    [activeEndpoint?.localPreviewUrl],
  );

  const activeFrameUrl = useMemo(() => {
    if (activeEndpoint !== undefined && activeEndpoint.localPreviewUrl.length > 0) {
      return buildPreviewFrameUrl(activeEndpoint.localPreviewUrl, appliedPath);
    }
    return initialUrl;
  }, [activeEndpoint, appliedPath, initialUrl]);

  useEffect(() => {
    if (previewOrigin === undefined) {
      return;
    }
    const onMessage = (event: MessageEvent<unknown>) => {
      const picked = parseDesignElementPickedEvent(event, previewOrigin);
      if (picked !== undefined) {
        setPickedElement(picked);
      }
    };
    globalThis.window?.addEventListener("message", onMessage);
    return () => {
      globalThis.window?.removeEventListener("message", onMessage);
    };
  }, [previewOrigin]);

  const handleOpenPort = useCallback(
    (port: number, label = "", designModeEnabled = false) => {
      setPortError(undefined);
      setSelectedPort(port);
      setManualPortInput(String(port));
      openTunnel.mutate({
        sessionId,
        targetPort: port,
        label,
        designModeEnabled,
      });
    },
    [openTunnel, sessionId],
  );

  const handleManualOpenSubmit = (event: React.FormEvent) => {
    event.preventDefault();
    const port = parseValidPort(portInputValue);
    if (port === undefined) {
      setPortError(m.spec03_invalid_port());
      return;
    }
    const existing = endpoints.find((ep) => ep.targetPort === port);
    handleOpenPort(port, existing?.label ?? "", existing?.designModeEnabled ?? false);
  };

  const handleToggleDesignMode = () => {
    if (activeEndpoint === undefined) {
      return;
    }
    const nextEnabled = !activeEndpoint.designModeEnabled;
    openTunnel.mutate(
      {
        sessionId,
        targetPort: activeEndpoint.targetPort,
        label: activeEndpoint.label,
        designModeEnabled: nextEnabled,
      },
      {
        onSuccess: () => {
          if (!nextEnabled) {
            setPickedElement(undefined);
          }
          iframeRef.current?.contentWindow?.postMessage(
            { type: DESIGN_MODE_SET_MESSAGE_TYPE, enabled: nextEnabled },
            previewOrigin ?? "*",
          );
          setReloadNonce((n) => n + 1);
        },
      },
    );
  };

  const handleCloseActiveTunnel = () => {
    if (activeEndpoint === undefined || activeEndpoint.tunnelId.length === 0) {
      return;
    }
    closeTunnel.mutate(
      {
        sessionId,
        tunnelId: activeEndpoint.tunnelId,
      },
      {
        onSuccess: () => {
          setPickedElement(undefined);
        },
      },
    );
  };

  const handleSendPickedElement = () => {
    if (pickedElement === undefined) {
      return;
    }
    const markdown = formatPickedElementPrompt(pickedElement, operatorNote);
    const sentLocally = promptDispatch(sessionId, markdown);
    if (!sentLocally) {
      postInspectorPrompt(sessionId, markdown);
    }
    setOperatorNote("");
    setPickedElement(undefined);
  };

  const handleCopyPickedElement = async () => {
    if (pickedElement === undefined) {
      return;
    }
    const markdown = formatPickedElementPrompt(pickedElement, operatorNote);
    await globalThis.navigator?.clipboard?.writeText(markdown);
    setCopied(true);
    setTimeout(() => setCopied(false), 1_500);
  };

  const mutationError = openTunnel.error ?? closeTunnel.error ?? endpointsQuery.error;

  return (
    <div className="flex h-full min-h-0 w-full min-w-0 flex-1 flex-col overflow-hidden bg-side">
      {/* Row 1: Detected port chips + manual port tunnel control */}
      <div className="flex flex-wrap items-center gap-1.5 bg-s1 px-2.5 py-1.5">
        <div className="flex min-w-0 flex-1 flex-wrap items-center gap-1">
          {endpoints.length === 0 ? (
            <span className="text-[11px] text-tx3">{m.spec03_no_ports_detected()}</span>
          ) : (
            endpoints.map((ep) => {
              const isCurrent = activeEndpoint?.targetPort === ep.targetPort && ep.active;
              return (
                <button
                  key={`${ep.targetPort}-${ep.tunnelId}`}
                  type="button"
                  onClick={() => handleOpenPort(ep.targetPort, ep.label, ep.designModeEnabled)}
                  className={cn(
                    "inline-flex h-6 items-center gap-1.5 px-2 font-mono text-[11px] transition-colors",
                    isCurrent
                      ? "bg-ac text-ac-ink font-medium"
                      : ep.active
                        ? "bg-s3 text-foreground hover:bg-s4"
                        : "bg-s2 text-tx2 hover:bg-s3 hover:text-foreground",
                  )}
                >
                  <span
                    className={cn(
                      "size-1.5 rounded-full",
                      ep.active ? (isCurrent ? "bg-ac-ink" : "bg-ok") : "bg-tx3",
                    )}
                  />
                  :{ep.targetPort}
                  {ep.label.length > 0 ? (
                    <span className="font-sans text-[10.5px] opacity-80">{ep.label}</span>
                  ) : null}
                </button>
              );
            })
          )}
        </div>

        <form onSubmit={handleManualOpenSubmit} className="flex items-center gap-1">
          <Input
            value={portInputValue}
            onChange={(event) => {
              setManualPortInput(event.target.value);
              if (portError !== undefined) {
                setPortError(undefined);
              }
            }}
            placeholder={m.spec03_port_placeholder()}
            aria-label={m.spec03_port_placeholder()}
            className="h-6 w-24 px-2 font-mono text-xs"
          />
          <Button type="submit" variant="secondary" size="xs" disabled={openTunnel.isPending}>
            {m.spec03_open_tunnel()}
          </Button>
          {activeEndpoint !== undefined ? (
            <Button
              type="button"
              variant="ghost"
              size="xs"
              disabled={closeTunnel.isPending}
              onClick={handleCloseActiveTunnel}
            >
              {m.spec03_close_tunnel()}
            </Button>
          ) : null}
          <Button
            type="button"
            variant="ghost"
            size="icon-xs"
            aria-label={m.spec03_refresh_ports()}
            title={m.spec03_refresh_ports()}
            onClick={() => void invalidatePreviewEndpoints(sessionId)}
          >
            <RefreshCw className={cn("size-3.5", endpointsQuery.isFetching && "animate-spin")} />
          </Button>
        </form>
      </div>

      {/* Row 2: Isolated origin URL bar, Reload, Viewport presets, Design Mode, Pop out */}
      {activeEndpoint !== undefined && activeFrameUrl !== undefined ? (
        <div className="flex flex-wrap items-center gap-1.5 bg-s2 px-2.5 py-1">
          <Badge variant="outline" className="font-mono text-[10.5px]">
            {previewOrigin ?? `:${activeEndpoint.targetPort}`}
          </Badge>
          <form
            className="flex min-w-32 flex-1 items-center gap-1"
            onSubmit={(event) => {
              event.preventDefault();
              setAppliedPath(routePath);
              setReloadNonce((n) => n + 1);
            }}
          >
            <Input
              value={routePath}
              onChange={(event) => setRoutePath(event.target.value)}
              placeholder={m.spec03_path_placeholder()}
              aria-label={m.spec03_path_placeholder()}
              className="h-6 flex-1 px-2 font-mono text-xs"
            />
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label={m.spec03_reload()}
              title={m.spec03_reload()}
              onClick={() => {
                setAppliedPath(routePath);
                setReloadNonce((n) => n + 1);
              }}
            >
              <RefreshCw className="size-3.5" />
            </Button>
          </form>

          <div className="flex items-center gap-0.5 bg-s1 p-0.5">
            <Button
              type="button"
              variant={viewport === "desktop" ? "secondary" : "ghost"}
              size="icon-xs"
              aria-label={m.spec03_viewport_desktop()}
              title={m.spec03_viewport_desktop()}
              onClick={() => setViewport("desktop")}
            >
              <MonitorIcon className="size-3.5" />
            </Button>
            <Button
              type="button"
              variant={viewport === "tablet" ? "secondary" : "ghost"}
              size="icon-xs"
              aria-label={m.spec03_viewport_tablet()}
              title={m.spec03_viewport_tablet()}
              onClick={() => setViewport("tablet")}
            >
              <TabletIcon className="size-3.5" />
            </Button>
            <Button
              type="button"
              variant={viewport === "mobile" ? "secondary" : "ghost"}
              size="icon-xs"
              aria-label={m.spec03_viewport_mobile()}
              title={m.spec03_viewport_mobile()}
              onClick={() => setViewport("mobile")}
            >
              <SmartphoneIcon className="size-3.5" />
            </Button>
          </div>

          <Button
            type="button"
            variant={activeEndpoint.designModeEnabled ? "default" : "secondary"}
            size="xs"
            aria-pressed={activeEndpoint.designModeEnabled}
            disabled={openTunnel.isPending}
            onClick={handleToggleDesignMode}
            className="gap-1"
          >
            <CursorIcon className="size-3.5" />
            {m.spec03_design_mode()}
          </Button>

          <a
            href={activeFrameUrl}
            target="_blank"
            rel="noopener noreferrer"
            className="inline-flex h-6 items-center gap-1 bg-s3 px-2 text-xs text-tx2 hover:bg-s4 hover:text-foreground"
          >
            <ExternalLink className="size-3.5" />
            {m.spec03_pop_out()}
          </a>
        </div>
      ) : null}

      {portError !== undefined ? (
        <p role="alert" className="bg-err-soft px-3 py-1.5 text-xs text-err">
          {portError}
        </p>
      ) : null}
      {mutationError !== null && mutationError !== undefined ? (
        <p role="alert" className="bg-err-soft px-3 py-1.5 text-xs text-err">
          {describeConnectError(mutationError)}
        </p>
      ) : null}
      {activeEndpoint?.designModeEnabled && pickedElement === undefined ? (
        <div className="bg-s3 px-3 py-1 text-[11px] text-tx2">{m.spec03_design_mode_hint()}</div>
      ) : null}

      {/* Main isolated-origin iframe viewport */}
      <div className="flex min-h-0 flex-1 items-stretch justify-center overflow-auto bg-[#07080c]">
        {activeFrameUrl === undefined || activeFrameUrl.length === 0 ? (
          <div className="flex flex-1 items-center justify-center p-6">
            <EmptyState
              icon={<WindowIcon className="size-5" />}
              title={m.spec03_empty_title()}
              description={m.spec03_empty_description()}
            />
          </div>
        ) : (
          /* oxlint-disable react/iframe-missing-sandbox -- cross-origin isolated preview listener (ADR 0018: preview_port != admin_port) */
          <iframe
            ref={iframeRef}
            key={`${activeEndpoint?.tunnelId ?? "raw"}-${reloadNonce}`}
            title={activeEndpoint?.label || m.dock_iframe_title()}
            src={activeFrameUrl}
            sandbox="allow-scripts allow-forms allow-same-origin allow-popups"
            className={cn(
              "block h-full min-h-0 border-0 bg-white transition-[width] duration-150",
              VIEWPORT_WIDTH_CLASS[viewport],
            )}
          />
          /* oxlint-enable react/iframe-missing-sandbox */
        )}
      </div>

      {/* Picked DOM Element Inspector Card */}
      {pickedElement !== undefined ? (
        <div
          data-testid="design-mode-picked-card"
          className="flex shrink-0 flex-col gap-2 bg-s2 p-3"
        >
          <div className="flex items-start justify-between gap-2">
            <div className="min-w-0 flex-1">
              <div className="flex flex-wrap items-center gap-1.5">
                <span className="text-xs font-medium text-foreground">
                  {m.spec03_picked_heading()}
                </span>
                <Badge variant="ac" className="font-mono text-[10.5px]">
                  {`<${pickedElement.tagName}>`}
                </Badge>
                <span className="font-mono text-[11px] text-tx3">
                  {pickedElement.boundingBox.width} × {pickedElement.boundingBox.height}px
                </span>
                {pickedElement.frameworkSource !== undefined ? (
                  <span className="truncate font-mono text-[11px] text-tx2">
                    {pickedElement.frameworkSource}
                  </span>
                ) : null}
              </div>
              <p className="mt-0.5 truncate font-mono text-[11px] text-tx2">
                {pickedElement.selector}
              </p>
            </div>
            <Button
              type="button"
              variant="ghost"
              size="icon-xs"
              aria-label={m.spec03_picked_dismiss()}
              onClick={() => setPickedElement(undefined)}
            >
              <CloseIcon className="size-3.5" />
            </Button>
          </div>

          <div className="flex flex-wrap gap-1 font-mono text-[10.5px] text-tx3">
            {pickedElement.computedStyles.color !== undefined ? (
              <span className="bg-s3 px-1.5 py-0.5">
                color: {pickedElement.computedStyles.color}
              </span>
            ) : null}
            {pickedElement.computedStyles.backgroundColor !== undefined ? (
              <span className="bg-s3 px-1.5 py-0.5">
                bg: {pickedElement.computedStyles.backgroundColor}
              </span>
            ) : null}
            {pickedElement.computedStyles.fontSize !== undefined ? (
              <span className="bg-s3 px-1.5 py-0.5">
                font: {pickedElement.computedStyles.fontSize}
              </span>
            ) : null}
            {pickedElement.computedStyles.padding !== undefined ? (
              <span className="bg-s3 px-1.5 py-0.5">
                pad: {pickedElement.computedStyles.padding}
              </span>
            ) : null}
            {pickedElement.computedStyles.margin !== undefined ? (
              <span className="bg-s3 px-1.5 py-0.5">
                margin: {pickedElement.computedStyles.margin}
              </span>
            ) : null}
          </div>

          <div className="flex items-center gap-1.5">
            <Input
              value={operatorNote}
              onChange={(event) => setOperatorNote(event.target.value)}
              placeholder={m.spec03_picked_note_placeholder()}
              aria-label={m.spec03_picked_note_placeholder()}
              className="h-7 flex-1 text-xs"
              onKeyDown={(event) => {
                if (event.key === "Enter" && !event.shiftKey) {
                  event.preventDefault();
                  handleSendPickedElement();
                }
              }}
            />
            <Button
              type="button"
              variant="secondary"
              size="xs"
              onClick={() => void handleCopyPickedElement()}
              className="gap-1"
            >
              {copied ? <Check className="size-3.5" /> : <CopyIcon className="size-3.5" />}
              {copied ? m.spec03_picked_copied() : m.spec03_picked_copy()}
            </Button>
            <Button
              type="button"
              variant="default"
              size="xs"
              onClick={handleSendPickedElement}
              className="gap-1"
            >
              <SendIcon className="size-3.5" />
              {m.spec03_picked_send()}
            </Button>
          </div>
        </div>
      ) : null}
    </div>
  );
}
