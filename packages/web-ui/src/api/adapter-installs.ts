// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AdapterInstallState,
  AgentTransport,
  InstallAgentAdapterRequestSchema,
  ResolutionSource,
  type AdapterInstallEvent,
  type InstallAgentAdapterRequest,
} from "@soramux/proto-ts";
import { useSyncExternalStore } from "react";
import { m } from "../paraglide/messages.js";
import { getActiveClusterId } from "./cluster-selection";

export interface AdapterInstallJobState {
  readonly agentId: string;
  readonly clusterId: string;
  readonly version: string;
  readonly jobId: string;
  readonly state: AdapterInstallState;
  readonly message: string;
  readonly updatedAt: number;
}

const TERMINAL_STATES = new Set<AdapterInstallState>([
  AdapterInstallState.COMPLETED,
  AdapterInstallState.FAILED,
]);

export function isTerminalAdapterInstallState(state: AdapterInstallState): boolean {
  return TERMINAL_STATES.has(state);
}

/**
 * Latest install job per agent id. A module-scoped store (not React state) keeps
 * progress visible across the composer and Settings → Agents surfaces and lets
 * the single `EventStreamManager` patch it without React context.
 */
class AdapterInstallStore {
  readonly #jobs = new Map<string, AdapterInstallJobState>();
  readonly #listeners = new Set<() => void>();

  get(key: string): AdapterInstallJobState | undefined {
    return this.#jobs.get(key);
  }

  record(event: AdapterInstallEvent, clusterId: string): void {
    if (event.agentId.length === 0 || event.jobId.length === 0) {
      return;
    }
    this.#jobs.set(installKey(event.agentId, clusterId), {
      agentId: event.agentId,
      clusterId,
      version: event.version,
      jobId: event.jobId,
      state: event.state,
      message: event.message,
      updatedAt: Date.now(),
    });
    for (const listener of this.#listeners) {
      listener();
    }
  }

  /** The daemon reports `agent_id` without the canonical `registry:` prefix. */
  latestForProvider(providerId: string, clusterId: string): AdapterInstallJobState | undefined {
    const direct = this.#jobs.get(installKey(providerId, clusterId));
    if (direct !== undefined) {
      return direct;
    }
    if (!providerId.startsWith("registry:")) {
      return undefined;
    }
    return this.#jobs.get(installKey(providerId.slice("registry:".length), clusterId));
  }

  subscribe(listener: () => void): () => void {
    this.#listeners.add(listener);
    return () => {
      this.#listeners.delete(listener);
    };
  }

  snapshot(): readonly AdapterInstallJobState[] {
    return [...this.#jobs.values()];
  }
}

const store = new AdapterInstallStore();

let cachedSnapshot: readonly AdapterInstallJobState[] = [];

function installKey(agentId: string, clusterId: string): string {
  return `${clusterId}\u0000${agentId}`;
}

export function recordAdapterInstallEvent(event: AdapterInstallEvent, clusterId?: string): void {
  store.record(event, clusterId ?? getActiveClusterId());
  cachedSnapshot = store.snapshot();
}

export function adapterInstallJob(
  agentId: string,
  clusterId: string = getActiveClusterId(),
): AdapterInstallJobState | undefined {
  return store.latestForProvider(agentId, clusterId);
}

/**
 * Resolves with the first terminal (`COMPLETED` / `FAILED`) state for `jobId`.
 * Callers must start the install before awaiting: the store only holds states
 * that have already been observed via the RPC response or event stream.
 */
export function waitForAdapterInstallJob(
  agentId: string,
  jobId: string,
  clusterId: string = getActiveClusterId(),
): Promise<AdapterInstallJobState> {
  const current = adapterInstallJob(agentId, clusterId);
  if (
    current !== undefined &&
    current.jobId === jobId &&
    isTerminalAdapterInstallState(current.state)
  ) {
    return Promise.resolve(current);
  }
  return new Promise((resolve) => {
    const unsubscribe = store.subscribe(() => {
      const job = adapterInstallJob(agentId, clusterId);
      if (job === undefined || job.jobId !== jobId || !isTerminalAdapterInstallState(job.state)) {
        return;
      }
      unsubscribe();
      resolve(job);
    });
  });
}

export function useAdapterInstallJob(
  agentId: string,
  clusterId?: string,
): AdapterInstallJobState | undefined {
  void useSyncExternalStore(
    (listener) => store.subscribe(listener),
    () => cachedSnapshot,
    () => cachedSnapshot,
  );
  return adapterInstallJob(agentId, clusterId);
}

export interface PreflightInstallPlan {
  readonly needed: boolean;
  readonly request?: InstallAgentAdapterRequest;
  readonly reason?: string;
}

const BUILTIN_PROVIDER_IDS = new Set(["claude_code", "codex", "antigravity", "opencode", "cursor"]);

/**
 * Builds an `InstallAgentAdapterRequest` for built-in and registry ids. The
 * daemon accepts an optional `registry:` prefix, but stripping it keeps job
 * events (which report the bare registry id) easy to correlate.
 */
export function adapterInstallRequest(providerId: string): InstallAgentAdapterRequest | undefined {
  const isRegistry = providerId.startsWith("registry:");
  if (!isRegistry && !BUILTIN_PROVIDER_IDS.has(providerId)) {
    return undefined;
  }
  return create(InstallAgentAdapterRequestSchema, {
    agentId: isRegistry ? providerId.slice("registry:".length) : providerId,
    version: "",
    allowUnverified: false,
  });
}

/**
 * Decides whether `CreateSession` needs an `InstallAgentAdapter` preflight.
 *
 * The daemon resolves `RESOLUTION_SOURCE_RUNNER` agents through the pinned Tier-4
 * `npx`/`uvx` runner, which can exceed `CALL_TIMEOUT` on first use; ADR 0010 §8.2
 * requires the UI to cache the adapter first (or show the failure). Registry ids
 * use the bare registry id (`InstallAgentAdapterRequest.agent_id` strips `registry:`).
 */
export function planAdapterPreflight(args: {
  readonly providerId: string;
  readonly resolutionSource: number;
  readonly acpAvailable: boolean;
  readonly defaultTransport: number;
}): PreflightInstallPlan {
  const isTerminal =
    args.defaultTransport === AgentTransport.TERMINAL || args.providerId === "terminal";
  if (isTerminal) {
    return { needed: false, reason: "terminal sessions do not run an ACP adapter" };
  }
  if (args.resolutionSource !== ResolutionSource.RUNNER) {
    return { needed: false, reason: "adapter already resolved from a local tier" };
  }
  if (args.providerId.length === 0) {
    return { needed: false, reason: "no catalog row selected" };
  }
  const request = adapterInstallRequest(args.providerId);
  if (request === undefined) {
    return { needed: false, reason: "provider has no installable adapter" };
  }
  return {
    needed: true,
    request,
  };
}

/** Maps an install state to a human label for progress UI. */
export function adapterInstallStateLabel(state: AdapterInstallState): string {
  switch (state) {
    case AdapterInstallState.QUEUED:
      return m.adapter_state_queued();
    case AdapterInstallState.DOWNLOADING:
      return m.adapter_state_downloading();
    case AdapterInstallState.VERIFYING:
      return m.adapter_state_verifying();
    case AdapterInstallState.EXTRACTING:
      return m.adapter_state_extracting();
    case AdapterInstallState.INSTALLING_DEPS:
      return m.adapter_state_installing_dependencies();
    case AdapterInstallState.COMPLETED:
      return m.adapter_state_installed();
    case AdapterInstallState.FAILED:
      return m.adapter_state_failed();
    default:
      return m.adapter_state_preparing();
  }
}
