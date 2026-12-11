// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMutation, useQuery } from "@connectrpc/connect-query";
import { ClusterService } from "@soramux/proto-ts";
import { LOCAL_CLUSTER_ID } from "./cluster-selection";
import { listPeersQueryOptions } from "./cluster";
import { queryClient } from "./query-client";
import { getClusterTransport } from "./transport";

export function useListPairedDevices() {
  return useQuery(
    ClusterService.method.listPairedDevices,
    {},
    { transport: getClusterTransport(LOCAL_CLUSTER_ID) },
  );
}

export function useVapidPublicKey() {
  return useQuery(
    ClusterService.method.getVapidPublicKey,
    {},
    { transport: getClusterTransport(LOCAL_CLUSTER_ID) },
  );
}

export function useBootstrapSshPeer() {
  return useMutation(ClusterService.method.bootstrapSshPeer, {
    transport: getClusterTransport(LOCAL_CLUSTER_ID),
    onSuccess: () => {
      void queryClient.invalidateQueries({
        queryKey: listPeersQueryOptions(LOCAL_CLUSTER_ID).queryKey,
      });
    },
  });
}

export function useCreateMobilePairingInvite() {
  return useMutation(ClusterService.method.createMobilePairingInvite, {
    transport: getClusterTransport(LOCAL_CLUSTER_ID),
  });
}

export function useRevokePairedDevice() {
  return useMutation(ClusterService.method.revokePairedDevice, {
    transport: getClusterTransport(LOCAL_CLUSTER_ID),
  });
}

export function useRegisterPushSubscription() {
  return useMutation(ClusterService.method.registerPushSubscription, {
    transport: getClusterTransport(LOCAL_CLUSTER_ID),
  });
}

function decodeBase64UrlToUint8Array(base64Url: string): Uint8Array<ArrayBuffer> {
  const padding = "=".repeat((4 - (base64Url.length % 4)) % 4);
  const base64 = (base64Url + padding).replaceAll("-", "+").replaceAll("_", "/");
  const raw = atob(base64);
  const buffer = new ArrayBuffer(raw.length);
  const output = new Uint8Array(buffer);
  for (let index = 0; index < raw.length; index += 1) {
    output[index] = raw.codePointAt(index) ?? 0;
  }
  return output;
}

function encodeArrayBufferBase64Url(buffer: ArrayBuffer | null): string {
  if (buffer === null) {
    return "";
  }
  const bytes = new Uint8Array(buffer);
  let binary = "";
  for (const byte of bytes) {
    binary += String.fromCodePoint(byte);
  }
  return btoa(binary).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/u, "");
}

export interface BrowserPushKeys {
  readonly endpoint: string;
  readonly p256dhBase64url: string;
  readonly authBase64url: string;
}

export async function subscribeBrowserToWebPush(
  vapidPublicKeyBase64Url: string,
): Promise<BrowserPushKeys> {
  if (!("serviceWorker" in navigator) || !("PushManager" in globalThis)) {
    throw new Error("Web Push is not supported in this browser");
  }
  const permission = await Notification.requestPermission();
  if (permission !== "granted") {
    throw new Error("Notification permission was not granted");
  }
  const registration = await navigator.serviceWorker.register("/sw.js");
  await navigator.serviceWorker.ready;
  const subscription = await registration.pushManager.subscribe({
    userVisibleOnly: true,
    applicationServerKey: decodeBase64UrlToUint8Array(vapidPublicKeyBase64Url),
  });
  return {
    endpoint: subscription.endpoint,
    p256dhBase64url: encodeArrayBufferBase64Url(subscription.getKey("p256dh")),
    authBase64url: encodeArrayBufferBase64Url(subscription.getKey("auth")),
  };
}
