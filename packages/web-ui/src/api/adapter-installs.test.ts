// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AdapterInstallState,
  AgentTransport,
  ResolutionSource,
  AdapterInstallEventSchema,
} from "@soramux/proto-ts";
import { afterEach, describe, expect, it } from "vitest";
import { LOCAL_CLUSTER_ID, setActiveClusterId } from "./cluster-selection";
import { applyLocaleLocally } from "../platform/locale";
import {
  adapterInstallJob,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  planAdapterPreflight,
  recordAdapterInstallEvent,
  waitForAdapterInstallJob,
} from "./adapter-installs";

function event(agentId: string, jobId: string, state: AdapterInstallState, message = "") {
  return create(AdapterInstallEventSchema, { agentId, jobId, state, message });
}

afterEach(() => {
  setActiveClusterId(LOCAL_CLUSTER_ID);
  applyLocaleLocally("en");
});

describe("planAdapterPreflight", () => {
  it("requires an install only for runner-resolved ACP agents", () => {
    const plan = planAdapterPreflight({
      providerId: "claude_code",
      resolutionSource: ResolutionSource.RUNNER,
      acpAvailable: true,
      defaultTransport: AgentTransport.ACP,
    });
    expect(plan.needed).toBe(true);
    expect(plan.request).toMatchObject({
      agentId: "claude_code",
      version: "",
      allowUnverified: false,
    });

    expect(
      planAdapterPreflight({
        providerId: "codex",
        resolutionSource: ResolutionSource.NATIVE_PATH,
        acpAvailable: true,
        defaultTransport: AgentTransport.ACP,
      }).needed,
    ).toBe(false);
  });

  it("strips the registry: prefix from install requests", () => {
    const plan = planAdapterPreflight({
      providerId: "registry:goose",
      resolutionSource: ResolutionSource.RUNNER,
      acpAvailable: true,
      defaultTransport: AgentTransport.ACP,
    });
    expect(plan.request?.agentId).toBe("goose");
  });

  it("skips terminal rows and empty selections", () => {
    expect(
      planAdapterPreflight({
        providerId: "terminal",
        resolutionSource: ResolutionSource.RUNNER,
        acpAvailable: false,
        defaultTransport: AgentTransport.TERMINAL,
      }).needed,
    ).toBe(false);
    expect(
      planAdapterPreflight({
        providerId: "",
        resolutionSource: ResolutionSource.RUNNER,
        acpAvailable: false,
        defaultTransport: AgentTransport.ACP,
      }).needed,
    ).toBe(false);
  });
});

describe("adapter install job store", () => {
  it("tracks the latest job per cluster and exposes terminal states", () => {
    recordAdapterInstallEvent(
      event("claude_code", "job-1", AdapterInstallState.DOWNLOADING),
      LOCAL_CLUSTER_ID,
    );
    expect(adapterInstallJob("claude_code")?.state).toBe(AdapterInstallState.DOWNLOADING);
    expect(isTerminalAdapterInstallState(AdapterInstallState.DOWNLOADING)).toBe(false);

    recordAdapterInstallEvent(
      event("claude_code", "job-1", AdapterInstallState.COMPLETED),
      LOCAL_CLUSTER_ID,
    );
    expect(isTerminalAdapterInstallState(AdapterInstallState.COMPLETED)).toBe(true);
    expect(adapterInstallJob("claude_code")?.state).toBe(AdapterInstallState.COMPLETED);
    expect(adapterInstallJob("claude_code", "peer-a")).toBeUndefined();
  });

  it("resolves registry-prefixed provider ids to the daemon's bare agent id", () => {
    recordAdapterInstallEvent(
      event("goose", "job-9", AdapterInstallState.VERIFYING),
      LOCAL_CLUSTER_ID,
    );
    expect(adapterInstallJob("registry:goose")?.jobId).toBe("job-9");
  });

  it("waits for a matching job id to reach a terminal state", async () => {
    recordAdapterInstallEvent(
      event("codex", "job-old", AdapterInstallState.COMPLETED),
      LOCAL_CLUSTER_ID,
    );
    recordAdapterInstallEvent(
      event("codex", "job-new", AdapterInstallState.QUEUED),
      LOCAL_CLUSTER_ID,
    );
    let settled = false;
    const waiting = waitForAdapterInstallJob("codex", "job-new").then((job) => {
      settled = true;
      return job;
    });
    await Promise.resolve();
    expect(settled).toBe(false);
    recordAdapterInstallEvent(
      event("codex", "job-new", AdapterInstallState.FAILED, "checksum mismatch"),
      LOCAL_CLUSTER_ID,
    );
    const job = await waiting;
    expect(job.state).toBe(AdapterInstallState.FAILED);
    expect(job.message).toBe("checksum mismatch");
  });

  it("labels install states for progress UI", () => {
    expect(adapterInstallStateLabel(AdapterInstallState.DOWNLOADING)).toBe("Downloading");
    expect(adapterInstallStateLabel(AdapterInstallState.COMPLETED)).toBe("Installed");
    expect(adapterInstallStateLabel(AdapterInstallState.FAILED)).toBe("Install failed");
  });

  it("localizes install state labels at call time", () => {
    applyLocaleLocally("zh");
    expect(adapterInstallStateLabel(AdapterInstallState.DOWNLOADING)).toBe("下载中");
    expect(adapterInstallStateLabel(AdapterInstallState.COMPLETED)).toBe("已安装");
    expect(adapterInstallStateLabel(AdapterInstallState.FAILED)).toBe("安装失败");
  });
});
