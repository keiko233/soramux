// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { QueryClient } from "@tanstack/react-query";
import { GetQuotaSnapshotsResponseSchema, QuotaSnapshotSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { clusterTransportKey } from "./cluster-selection";
import { patchQuotaSnapshotCaches, patchQuotaSnapshotsResponse } from "./accounts";

function queryKey(methodName: string, input: Record<string, unknown> = {}) {
  return [
    "connect-query",
    {
      serviceName: "soramux.v1.AccountService",
      methodName,
      input,
      cardinality: "finite",
      transport: clusterTransportKey("local"),
    },
  ];
}

describe("quota cache patching", () => {
  it("upserts one snapshot into all matching profile caches", () => {
    const client = new QueryClient();
    const allKey = queryKey("GetQuotaSnapshots");
    const filteredKey = queryKey("GetQuotaSnapshots", { profileIds: ["p1"] });
    const otherKey = queryKey("GetQuotaSnapshots", { profileIds: ["p2"] });
    client.setQueryData(allKey, { snapshots: [] });
    client.setQueryData(filteredKey, { snapshots: [] });
    client.setQueryData(otherKey, { snapshots: [] });

    patchQuotaSnapshotCaches(
      client,
      create(QuotaSnapshotSchema, { profileId: "p1", fetchedUnixMs: 10n }),
    );

    expect(
      client.getQueryData<{ snapshots: { fetchedUnixMs: bigint }[] }>(allKey)?.snapshots[0]
        ?.fetchedUnixMs,
    ).toBe(10n);
    expect(client.getQueryData<{ snapshots: unknown[] }>(filteredKey)?.snapshots).toHaveLength(1);
    expect(client.getQueryData<{ snapshots: unknown[] }>(otherKey)?.snapshots).toHaveLength(0);
  });

  it("replaces an existing snapshot and patches a whole response", () => {
    const client = new QueryClient();
    const key = queryKey("GetQuotaSnapshots");
    client.setQueryData(key, {
      snapshots: [
        create(QuotaSnapshotSchema, { profileId: "p1", fetchedUnixMs: 1n }),
        create(QuotaSnapshotSchema, { profileId: "p2", fetchedUnixMs: 1n }),
      ],
    });
    const response = create(GetQuotaSnapshotsResponseSchema, {
      snapshots: [
        create(QuotaSnapshotSchema, { profileId: "p1", fetchedUnixMs: 2n }),
        create(QuotaSnapshotSchema, { profileId: "p3", fetchedUnixMs: 2n }),
      ],
    });

    patchQuotaSnapshotsResponse(client, response);

    const snapshots = client.getQueryData<{
      snapshots: { profileId: string; fetchedUnixMs: bigint }[];
    }>(key)?.snapshots;
    expect(snapshots?.map((snapshot) => [snapshot.profileId, snapshot.fetchedUnixMs])).toEqual([
      ["p1", 2n],
      ["p2", 1n],
      ["p3", 2n],
    ]);
  });
});
