// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect } from "react";
import { applyLocaleLocally, useLocale } from "../../../../platform/locale";
import { WindowHostProvider } from "../../../../platform/window-host-provider";
import { useWindowLifecycle } from "../../../../platform/use-window-lifecycle";
import { connectWindowBridgeClient } from "../../../../platform/window-bridge";
import { PopoutWindowSurface } from "./popout-window-surface";
import { usePopoutBridge } from "./use-popout-bridge";

/**
 * Standalone `window.open` route. The child must attach its `WindowBridge`
 * handshake before `useWindowLifecycle()` boots `EventHub`, otherwise the
 * `bridge:init` token (memory-only, never in the URL) arrives too late for
 * the first RPC.
 */
export function PopoutWindowShell({ windowId }: { readonly windowId: string }) {
  useLocale();
  return (
    <WindowHostProvider currentWindow="popout">
      <PopoutWindowFrame key={windowId} windowId={windowId} />
    </WindowHostProvider>
  );
}

function PopoutWindowFrame({ windowId }: { readonly windowId: string }) {
  usePopoutConnection(windowId);
  useWindowLifecycle();
  const bridge = usePopoutBridge(windowId);
  useEffect(() => {
    if (bridge.locale !== undefined) {
      applyLocaleLocally(bridge.locale);
    }
  }, [bridge.locale]);

  return (
    <PopoutWindowSurface
      windowId={windowId}
      bridge={bridge}
      onDockBack={() => {
        bridge.send({
          type: "panel:dock-back",
          workspaceId: bridge.workspaceId ?? "workspace",
          reason: "manual",
        });
        globalThis.window?.close();
      }}
    />
  );
}

/**
 * Starts the opener handshake on first paint and adopts host-provided locale
 * before the event lifecycle runs. `usePopoutBridge()` subscribes separately
 * for UI state; both observe the same shared client.
 */
function usePopoutConnection(windowId: string): void {
  useEffect(() => {
    connectWindowBridgeClient(windowId, "popout");
  }, [windowId]);
}
