import type { Interceptor } from "@connectrpc/connect";
import { createConnectTransport } from "@connectrpc/connect-web";

/**
 * The `--web` bridge (SPEC §6) hands the bearer token to the browser via the URL
 * fragment (`#token=…`). Read it on every request so a rotated token is picked up.
 */
function readBearerToken(): string | undefined {
  const rawHash = location.hash.startsWith("#") ? location.hash.slice(1) : location.hash;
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

export const transport = createConnectTransport({
  baseUrl: location.origin,
  interceptors: [bearerInterceptor],
});
