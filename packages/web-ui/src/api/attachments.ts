// SPDX-License-Identifier: AGPL-3.0-or-later

import { skipToken, useMutation, useQuery } from "@connectrpc/connect-query";
import { SessionService } from "@soramux/proto-ts";
import { useEffect, useSyncExternalStore } from "react";
import { useClusterTransport } from "./transport";

const OBJECT_URL_CACHE_LIMIT = 8;
const objectUrls = new Map<string, string>();
const objectUrlListeners = new Set<() => void>();

function notifyObjectUrls(): void {
  for (const listener of objectUrlListeners) {
    listener();
  }
}

function rememberObjectUrl(attachmentId: string, url: string): void {
  const existing = objectUrls.get(attachmentId);
  if (existing !== undefined) {
    URL.revokeObjectURL(url);
    return;
  }
  objectUrls.set(attachmentId, url);
  notifyObjectUrls();
  while (objectUrls.size > OBJECT_URL_CACHE_LIMIT) {
    const oldest = objectUrls.keys().next().value;
    if (oldest === undefined) {
      break;
    }
    const stale = objectUrls.get(oldest);
    objectUrls.delete(oldest);
    if (stale !== undefined) {
      URL.revokeObjectURL(stale);
    }
  }
  notifyObjectUrls();
}

/** Returns the cached preview URL for `attachmentId`, if one has already been created. */
export function getCachedAttachmentObjectUrl(attachmentId: string): string | undefined {
  return objectUrls.get(attachmentId);
}

export function useUploadAttachment() {
  const transport = useClusterTransport();
  return useMutation(SessionService.method.uploadAttachment, { transport });
}

export function useAttachment(attachmentId: string | undefined, enabled = true) {
  const transport = useClusterTransport();
  return useQuery(
    SessionService.method.getAttachment,
    !enabled || attachmentId === undefined || attachmentId.length === 0
      ? skipToken
      : { attachmentId },
    {
      transport,
      staleTime: Number.POSITIVE_INFINITY,
      gcTime: Number.POSITIVE_INFINITY,
    },
  );
}

/**
 * Resolves an attachment payload into a stable object URL suitable for `<img>` previews.
 * URLs are cached per attachment and revoked only when the LRU evicts them.
 */
export function useAttachmentObjectUrl(attachmentId: string | undefined): {
  readonly url: string | undefined;
  readonly isLoading: boolean;
} {
  const attachment = useAttachment(attachmentId);
  const url = useSyncExternalStore(
    (listener) => {
      objectUrlListeners.add(listener);
      return () => objectUrlListeners.delete(listener);
    },
    () => (attachmentId === undefined ? undefined : objectUrls.get(attachmentId)),
  );

  useEffect(() => {
    if (attachmentId === undefined || attachment.data === undefined) {
      return;
    }
    const cached = objectUrls.get(attachmentId);
    if (cached !== undefined) {
      return;
    }
    const mimeType = attachment.data.attachment?.mimeType || "application/octet-stream";
    const blob = new Blob([new Uint8Array(attachment.data.data)], { type: mimeType });
    const created = URL.createObjectURL(blob);
    rememberObjectUrl(attachmentId, created);
  }, [attachment.data, attachmentId]);

  return {
    url,
    isLoading: attachment.isPending && attachmentId !== undefined && url === undefined,
  };
}
