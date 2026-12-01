import { addStaticKeyToTransport } from "@connectrpc/connect-query";
import type { Interceptor, Transport } from "@connectrpc/connect";
import { createConnectTransport } from "@connectrpc/connect-web";
import {
  applyClusterHeader,
  clusterTransportKey,
  normalizeClusterId,
  useActiveClusterId,
} from "./cluster-selection";

/**
 * The `--web` bridge (SPEC §6) hands the bearer token to the browser via the URL
 * fragment (`#token=…`). Read it on every request so a rotated token is picked up.
 */
export function readBearerToken(): string | undefined {
  if (typeof globalThis.location === "undefined") {
    return undefined;
  }
  const rawHash = globalThis.location.hash.startsWith("#")
    ? globalThis.location.hash.slice(1)
    : globalThis.location.hash;
  const token = new URLSearchParams(rawHash).get("token");
  return token && token.length > 0 ? token : undefined;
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
