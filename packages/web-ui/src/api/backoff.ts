export interface BackoffOptions {
  readonly baseMs?: number;
  readonly capMs?: number;
  readonly random?: () => number;
}

const DEFAULT_BASE_MS = 500;
const DEFAULT_CAP_MS = 30_000;

/**
 * Jittered exponential backoff ("equal jitter"): the ceiling doubles each
 * attempt up to `capMs`, and the returned delay lands in the top half of that
 * window, so retries spread out without ever exceeding the cap.
 */
export function backoffDelay(attempt: number, options: BackoffOptions = {}): number {
  const baseMs = options.baseMs ?? DEFAULT_BASE_MS;
  const capMs = options.capMs ?? DEFAULT_CAP_MS;
  const random = options.random ?? Math.random;
  const exponential = baseMs * 2 ** Math.max(0, Math.floor(attempt));
  const capped = Math.min(capMs, exponential);
  const jittered = capped / 2 + random() * (capped / 2);
  return Math.min(capMs, Math.round(jittered));
}
