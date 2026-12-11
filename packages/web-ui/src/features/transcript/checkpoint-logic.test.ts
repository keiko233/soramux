// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import { SessionCheckpointSchema } from "@soramux/proto-ts";
import { describe, expect, it } from "vitest";
import { mergeCheckpointIntoList } from "../../api/session-turns";
import { mapUserItemsToCheckpoints, summarizeTurnCheckpoints } from "./checkpoint-strip";

describe("checkpoint logic", () => {
  it("pairs pre_turn and post_turn checkpoints while skipping pre_rewind backups", () => {
    const checkpoints = [
      create(SessionCheckpointSchema, {
        checkpointId: "c1-pre",
        sessionId: "s1",
        turnNumber: 1,
        phase: "pre_turn",
        treeOid: "tree-1-pre",
        promptExcerpt: "First prompt",
        createdUnixMs: 100n,
      }),
      create(SessionCheckpointSchema, {
        checkpointId: "c1-post",
        sessionId: "s1",
        turnNumber: 1,
        phase: "post_turn",
        treeOid: "tree-1-post",
        filesChanged: 3,
        insertions: 42,
        deletions: 7,
        createdUnixMs: 200n,
      }),
      create(SessionCheckpointSchema, {
        checkpointId: "c-backup",
        sessionId: "s1",
        turnNumber: 1,
        phase: "pre_rewind",
        treeOid: "tree-backup",
        createdUnixMs: 250n,
      }),
      create(SessionCheckpointSchema, {
        checkpointId: "c2-pre",
        sessionId: "s1",
        turnNumber: 2,
        phase: "pre_turn",
        treeOid: "",
        promptExcerpt: "In-flight turn",
        createdUnixMs: 300n,
      }),
    ];

    const summaries = summarizeTurnCheckpoints(checkpoints);
    expect(summaries).toHaveLength(2);
    expect(summaries[0]).toEqual({
      turnNumber: 1,
      rewindCheckpointId: "c1-pre",
      forkCheckpointId: "c1-post",
      hasGitTree: true,
      filesChanged: 3,
      insertions: 42,
      deletions: 7,
      promptExcerpt: "First prompt",
    });
    expect(summaries[1]).toEqual({
      turnNumber: 2,
      rewindCheckpointId: "c2-pre",
      forkCheckpointId: "c2-pre",
      hasGitTree: false,
      filesChanged: 0,
      insertions: 0,
      deletions: 0,
      promptExcerpt: "In-flight turn",
    });

    const mapped = mapUserItemsToCheckpoints(["u1", "u5"], summaries);
    expect(mapped.get("u1")?.rewindCheckpointId).toBe("c1-pre");
    expect(mapped.get("u5")?.forkCheckpointId).toBe("c2-pre");
  });

  it("merges incoming checkpointCreated events idempotently in chronological order", () => {
    const first = create(SessionCheckpointSchema, {
      checkpointId: "c2",
      sessionId: "s1",
      turnNumber: 2,
      phase: "pre_turn",
      createdUnixMs: 200n,
    });
    const earlier = create(SessionCheckpointSchema, {
      checkpointId: "c1",
      sessionId: "s1",
      turnNumber: 1,
      phase: "post_turn",
      filesChanged: 1,
      createdUnixMs: 100n,
    });
    const updatedEarlier = create(SessionCheckpointSchema, {
      checkpointId: "c1",
      sessionId: "s1",
      turnNumber: 1,
      phase: "post_turn",
      filesChanged: 4,
      createdUnixMs: 100n,
    });

    const merged = mergeCheckpointIntoList([first], earlier);
    expect(merged.map((c) => c.checkpointId)).toEqual(["c1", "c2"]);
    const replaced = mergeCheckpointIntoList(merged, updatedEarlier);
    expect(replaced).toHaveLength(2);
    expect(replaced[0]?.filesChanged).toBe(4);
  });
});
