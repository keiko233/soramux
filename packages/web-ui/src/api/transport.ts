// SPDX-License-Identifier: AGPL-3.0-or-later

import { addStaticKeyToTransport } from "@connectrpc/connect-query";
import type { Interceptor, Transport } from "@connectrpc/connect";
import { createConnectTransport } from "@connectrpc/connect-web";
import {
  applyClusterHeader,
  clusterTransportKey,
  normalizeClusterId,
  useActiveClusterId,
} from "./cluster-selection";

const SESSION_TOKEN_KEY = "soramux:bearer-token";

function readSessionToken(): string | undefined {
  try {
    const stored = globalThis.sessionStorage?.getItem(SESSION_TOKEN_KEY) ?? null;
    return stored && stored.length > 0 ? stored : undefined;
  } catch {
    return undefined;
  }
}

function writeSessionToken(token: string): void {
  try {
    globalThis.sessionStorage?.setItem(SESSION_TOKEN_KEY, token);
  } catch {
    // Ignore storage errors in restricted contexts or non-browser tests.
  }
}

/**
 * The `--web` bridge (SPEC §6) hands the bearer token to the browser via the URL
 * fragment (`#token=…`). Persist it in tab-scoped `sessionStorage` so child
 * window iframes and subsequent client-side route transitions keep the token
 * without leaking it to HTTP requests or Referer headers.
 */
export function readBearerToken(): string | undefined {
  if (typeof globalThis.location !== "undefined") {
    const rawHash = globalThis.location.hash.startsWith("#")
      ? globalThis.location.hash.slice(1)
      : globalThis.location.hash;
    const token = new URLSearchParams(rawHash).get("token");
    if (token && token.length > 0) {
      writeSessionToken(token);
      return token;
    }
  }
  return readSessionToken();
}

/**
 * Attaches `#token=…` to a relative route path when a bearer token is active,
 * preserving fragment-only authentication across newly opened child window frames.
 */
export function appendTokenHash(path: string, token = readBearerToken()): string {
  if (token === undefined || token.length === 0) {
    return path;
  }
  const basePath = path.split("#")[0] ?? path;
  const params = new URLSearchParams({ token });
  return `${basePath}#${params.toString()}`;
}

const bearerInterceptor: Interceptor = (next) => async (request) => {
  const token = readBearerToken();
  if (token !== undefined) {
    request.header.set("Authorization", `Bearer ${token}`);
  }
  return next(request);
};

function clusterInterceptor(clusterId: string): Interceptor {
  return (next) => async (request) => {
    applyClusterHeader(request.header, clusterId);
    return next(request);
  };
}

const baseUrl =
  typeof globalThis.location !== "undefined" ? globalThis.location.origin : "http://127.0.0.1:0";

const transportsByCluster = new Map<string, Transport>();

export function getClusterTransport(clusterId: string): Transport {
  const normalized = normalizeClusterId(clusterId);
  const existing = transportsByCluster.get(normalized);
  if (existing !== undefined) {
    return existing;
  }
  const transport = addStaticKeyToTransport(
    createConnectTransport({
      baseUrl,
      interceptors: [bearerInterceptor, clusterInterceptor(normalized)],
    }),
    clusterTransportKey(normalized),
  );
  transportsByCluster.set(normalized, transport);
  return transport;
}

export function useClusterTransport(): Transport {
  return getClusterTransport(useActiveClusterId());
}
