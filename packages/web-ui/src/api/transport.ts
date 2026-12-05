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

let memoryBearerToken: string | undefined;

function readSessionToken(): string | undefined {
  if (memoryBearerToken !== undefined) {
    return memoryBearerToken;
  }
  try {
    const stored = globalThis.sessionStorage?.getItem(SESSION_TOKEN_KEY) ?? null;
    if (stored && stored.length > 0) {
      memoryBearerToken = stored;
      return stored;
    }
    return undefined;
  } catch {
    return undefined;
  }
}

function writeSessionToken(token: string): void {
  memoryBearerToken = token;
  try {
    globalThis.sessionStorage?.setItem(SESSION_TOKEN_KEY, token);
  } catch {
    // Ignore storage errors in restricted contexts or non-browser tests.
  }
}

/**
 * Receives a loopback bearer token from a verified same-origin host over
 * `WindowBridge` (for `window.open` pop-outs whose clean URL never carries
 * `#token=…`). Keeps the token in this tab's memory and `sessionStorage` so
 * later unary RPCs authenticate without putting it in visible URLs or logs.
 */
export function setBearerToken(token: string): void {
  const normalized = token.trim();
  if (normalized.length === 0) {
    return;
  }
  writeSessionToken(normalized);
}

/** Test-only reset for module-scoped token state. */
export function resetBearerTokenForTest(): void {
  memoryBearerToken = undefined;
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

function explicitBearerInterceptor(token: string): Interceptor {
  return (next) => async (request) => {
    if (token.length > 0) {
      request.header.set("Authorization", `Bearer ${token}`);
    }
    return next(request);
  };
}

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

/**
 * Explicit-token transport for the shared EventHub worker. Worker globals have
 * no tab-scoped `sessionStorage`, so `hub:auth` carries the loopback bearer
 * token there in memory; this transport applies it to every RPC header without
 * logging or persisting it in the worker.
 */
export function getEventHubTransport(clusterId: string, token: string): Transport {
  const normalized = normalizeClusterId(clusterId);
  return createConnectTransport({
    baseUrl,
    interceptors: [explicitBearerInterceptor(token), clusterInterceptor(normalized)],
  });
}

export function useClusterTransport(): Transport {
  return getClusterTransport(useActiveClusterId());
}
