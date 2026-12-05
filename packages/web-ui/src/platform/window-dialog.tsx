// SPDX-License-Identifier: AGPL-3.0-or-later

import { Dialog as DialogPrimitive } from "radix-ui";
import { useNavigate } from "@tanstack/react-router";
import { useEffect, useRef, useState } from "react";
import XIcon from "~icons/solar/close-linear";
import { Button } from "../components/ui/button";
import { m } from "../paraglide/messages.js";
import { useLocale } from "./locale";
import { getWindowBridgeHost } from "./window-bridge";
import { getWindowBus } from "./window-bus";
import { buildWebWindowUrl, type ResolvedWindowTarget } from "./window-spec";

interface WindowDialogProps {
  readonly target: ResolvedWindowTarget | undefined;
  readonly onClose: () => void;
}

function WindowFrame({
  src,
  title,
  loadingLabel,
  windowId,
}: {
  readonly src: string;
  readonly title: string;
  readonly loadingLabel: string;
  readonly windowId: string;
}) {
  const [loaded, setLoaded] = useState(false);
  const iframeRef = useRef<HTMLIFrameElement>(null);
  const registeredRef = useRef(false);

  useEffect(() => {
    const host = getWindowBridgeHost();
    return () => {
      host.unregisterChild(windowId);
    };
  }, [windowId]);

  const registerFrame = () => {
    if (registeredRef.current) {
      setLoaded(true);
      return;
    }
    const contentWindow = iframeRef.current?.contentWindow;
    if (contentWindow !== null && contentWindow !== undefined) {
      getWindowBridgeHost().registerChildWithId(contentWindow, "iframe", windowId);
      registeredRef.current = true;
    }
    setLoaded(true);
  };

  return (
    <div className="relative flex min-h-0 flex-1 flex-col overflow-hidden bg-background">
      {!loaded ? (
        <div className="pointer-events-none absolute inset-0 flex items-center justify-center bg-background text-xs text-tx3">
          {loadingLabel}
        </div>
      ) : null}
      {/* oxlint-disable-next-line react/iframe-missing-sandbox -- trusted same-origin app route */}
      <iframe
        ref={iframeRef}
        title={title}
        src={src}
        className="block h-full w-full flex-1 border-0 bg-background"
        onLoad={registerFrame}
      />
    </div>
  );
}

/**
 * Web-only child window host: renders the target route inside a Radix Dialog +
 * same-origin iframe so the child window manages its own TanStack Router,
 * QueryClient, and EventStream lifecycle just like a native desktop window.
 */
export function WindowDialog({ target, onClose }: WindowDialogProps) {
  useLocale();
  const navigate = useNavigate();
  const frameSrc = target ? buildWebWindowUrl(target.path) : undefined;
  const title = target?.title ?? m.window_title_fallback();
  const description = target?.description ?? m.window_description_fallback();

  // A settings window that creates a session (e.g. "Sign in via terminal")
  // hands the new id back so the main router can focus it without closing the
  // settings dialog underneath.
  useEffect(() => {
    const bus = getWindowBus();
    const unsubscribe = bus.subscribe((message) => {
      if (message.type !== "session:open") {
        return;
      }
      void navigate({
        to: "/session/$sessionId",
        params: { sessionId: message.sessionId },
      });
    });
    return unsubscribe;
  }, [navigate]);

  return (
    <DialogPrimitive.Root
      open={target !== undefined}
      onOpenChange={(open) => {
        if (!open) {
          onClose();
        }
      }}
    >
      <DialogPrimitive.Portal>
        <DialogPrimitive.Overlay className="fixed inset-0 z-40 bg-background/80" />
        <DialogPrimitive.Content className="fixed top-1/2 left-1/2 z-50 flex h-[min(92vh,50rem)] w-[min(96vw,73.75rem)] -translate-x-1/2 -translate-y-1/2 flex-col overflow-hidden border-0 bg-background shadow-dialog focus-visible:outline-none">
          <header className="flex h-10 shrink-0 items-center justify-between gap-4 bg-side px-4">
            <div className="flex min-w-0 items-center gap-3">
              <span className="flex size-6 shrink-0 items-center justify-center bg-ac text-[11px] font-bold text-ac-ink">
                s
              </span>
              <DialogPrimitive.Title className="truncate text-[13px] font-semibold text-foreground">
                {title}
              </DialogPrimitive.Title>
              <DialogPrimitive.Description className="sr-only">
                {description}
              </DialogPrimitive.Description>
            </div>
            <DialogPrimitive.Close asChild>
              <Button variant="ghost" size="sm" aria-label={m.window_close()}>
                <XIcon className="size-4" />
              </Button>
            </DialogPrimitive.Close>
          </header>

          {frameSrc !== undefined && target !== undefined ? (
            <WindowFrame
              key={`${target.kind}:${frameSrc}`}
              src={frameSrc}
              title={title}
              loadingLabel={m.window_loading()}
              windowId={`dialog-${target.kind}`}
            />
          ) : null}
        </DialogPrimitive.Content>
      </DialogPrimitive.Portal>
    </DialogPrimitive.Root>
  );
}
