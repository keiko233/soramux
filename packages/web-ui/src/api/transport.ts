import type { Interceptor } from "@connectrpc/connect";
import { createConnectTransport } from "@connectrpc/connect-web";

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

const baseUrl =
  typeof globalThis.location !== "undefined" ? globalThis.location.origin : "http://127.0.0.1:0";

export const transport = createConnectTransport({
  baseUrl,
  interceptors: [bearerInterceptor],
});
