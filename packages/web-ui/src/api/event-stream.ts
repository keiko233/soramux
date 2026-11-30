import { Code, ConnectError, createClient, type Transport } from "@connectrpc/connect";
import { SessionService, type DaemonEvent } from "@soramux/proto-ts";
import { backoffDelay } from "./backoff";

export type EventListener = (event: DaemonEvent) => void;
export type ResyncListener = () => void;

/**
 * Owns the single `WatchEvents` server stream. It tracks the last sequence
 * number, reconnects with jittered exponential backoff, and fans events out to
 * subscribers. This is the only place in `src/` allowed to hold the raw client.
 */
export class EventStreamManager {
  readonly #client;
  readonly #listeners = new Set<EventListener>();
  readonly #resyncListeners = new Set<ResyncListener>();
  #lastSeq = 0n;
  #attempt = 0;
  #running = false;
  #controller: AbortController | undefined;
  #sleepTimer: ReturnType<typeof setTimeout> | undefined;
  #sleepResolve: (() => void) | undefined;

  constructor(transport: Transport) {
    this.#client = createClient(SessionService, transport);
  }

  subscribe(listener: EventListener): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  /**
   * Called when the cursor fell out of the daemon's retained window
   * (`out_of_range`): callers must invalidate their snapshots (re-run the List/Get RPCs).
   */
  onResync(listener: ResyncListener): () => void {
    this.#resyncListeners.add(listener);
    return () => {
      this.#resyncListeners.delete(listener);
    };
  }

  start(): void {
    if (this.#running) {
      return;
    }
    this.#running = true;
    void this.#run();
  }

  stop(): void {
    this.#running = false;
    this.#controller?.abort();
    if (this.#sleepTimer !== undefined) {
      clearTimeout(this.#sleepTimer);
      this.#sleepTimer = undefined;
    }
    this.#sleepResolve?.();
    this.#sleepResolve = undefined;
  }

  async #run(): Promise<void> {
    while (this.#running) {
      this.#controller = new AbortController();
      const signal = this.#controller.signal;
      try {
        const stream = this.#client.watchEvents({ afterSeq: this.#lastSeq }, { signal });
        for await (const event of stream) {
          if (event.seq > this.#lastSeq) {
            this.#lastSeq = event.seq;
          }
          this.#attempt = 0;
          for (const listener of this.#listeners) {
            listener(event);
          }
        }
      } catch (error) {
        if (ConnectError.from(error).code === Code.OutOfRange) {
          // Cursor too old: resume live-only and ask consumers to re-snapshot.
          this.#lastSeq = 0n;
          for (const listener of this.#resyncListeners) {
            listener();
          }
          continue;
        }
        // Network error or abort: fall through to the backoff below.
      }
      if (!this.#running) {
        return;
      }
      await this.#sleep(backoffDelay(this.#attempt));
      this.#attempt += 1;
    }
  }

  #sleep(ms: number): Promise<void> {
    return new Promise((resolve) => {
      this.#sleepResolve = resolve;
      this.#sleepTimer = setTimeout(() => {
        this.#sleepTimer = undefined;
        this.#sleepResolve = undefined;
        resolve();
      }, ms);
    });
  }
}
