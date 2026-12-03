// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  ClusterRefSchema,
  HostDirEntrySchema,
  PeerNodeSchema,
  ProjectSchema,
} from "@soramux/proto-ts";
import { afterEach, describe, expect, it } from "vitest";
import { applyLocaleLocally } from "../../../../platform/locale";
import {
  buildMachineOptions,
  buildPathBreadcrumbs,
  filterHostDirs,
  filterProjectsForPicker,
  formatProjectRecency,
  isDirectPathQuery,
  pathBasename,
} from "./project-picker-state";

describe("project-picker-state", () => {
  afterEach(() => {
    applyLocaleLocally("en");
  });

  it("builds machine options with local node first followed by deduplicated peers", () => {
    const selfRef = create(ClusterRefSchema, {
      clusterId: "local",
      displayName: "workstation",
      os: "linux",
    });
    const peers = [
      create(PeerNodeSchema, {
        ref: create(ClusterRefSchema, {
          clusterId: "build-server",
          displayName: "build-server",
          os: "linux",
        }),
        online: true,
        rttMs: 12,
      }),
      create(PeerNodeSchema, {
        ref: create(ClusterRefSchema, {
          clusterId: "macbook",
          displayName: "macbook",
          os: "macos",
        }),
        online: false,
      }),
    ];

    expect(buildMachineOptions(selfRef, peers)).toEqual([
      {
        clusterId: "local",
        displayName: "workstation",
        description: "This machine · Linux",
        online: true,
        isLocal: true,
      },
      {
        clusterId: "build-server",
        displayName: "build-server",
        description: "Peer · Linux · 12 ms",
        online: true,
        isLocal: false,
      },
      {
        clusterId: "macbook",
        displayName: "macbook",
        description: "Peer · macOS · offline",
        online: false,
        isLocal: false,
      },
    ]);
  });

  it("filters projects by machine and search query, ordered by recency", () => {
    const projects = [
      create(ProjectSchema, {
        projectId: "p1",
        clusterId: "local",
        name: "dotfiles",
        repoRoot: "/home/dev/dotfiles",
        lastUsedUnixMs: 1_000n,
      }),
      create(ProjectSchema, {
        projectId: "p2",
        clusterId: "local",
        name: "soramux",
        repoRoot: "/home/dev/Code/soramux",
        lastUsedUnixMs: 5_000n,
      }),
      create(ProjectSchema, {
        projectId: "p3",
        clusterId: "build-server",
        name: "infra",
        repoRoot: "/srv/repos/infra",
        lastUsedUnixMs: 9_000n,
      }),
    ];

    expect(
      filterProjectsForPicker(projects, { clusterId: "local", query: "" }).map((p) => p.name),
    ).toEqual(["soramux", "dotfiles"]);

    expect(
      filterProjectsForPicker(projects, { clusterId: "local", query: "code/" }).map((p) => p.name),
    ).toEqual(["soramux"]);

    expect(
      filterProjectsForPicker(projects, { clusterId: "build-server", query: "" }).map(
        (p) => p.name,
      ),
    ).toEqual(["infra"]);
  });

  it("detects direct path queries and filters host directory entries", () => {
    expect(isDirectPathQuery("~/Code/soramux")).toBe(true);
    expect(isDirectPathQuery("/srv/repos")).toBe(true);
    expect(isDirectPathQuery("soramux")).toBe(false);

    const entries = [
      create(HostDirEntrySchema, {
        name: "soramux",
        path: "/home/dev/Code/soramux",
        isDir: true,
        isGitRepo: true,
        gitBranch: "feat/web-ui-v2",
      }),
      create(HostDirEntrySchema, {
        name: "notes",
        path: "/home/dev/Code/notes",
        isDir: true,
        isGitRepo: false,
      }),
    ];

    expect(filterHostDirs(entries, "web-ui").map((e) => e.name)).toEqual(["soramux"]);
    expect(filterHostDirs(entries, "/srv/other").map((e) => e.name)).toEqual(["soramux", "notes"]);
  });

  it("builds clickable breadcrumbs confined to allowed roots", () => {
    expect(buildPathBreadcrumbs("/home/dev/Code/soramux", "/home/dev", ["/home/dev"])).toEqual([
      { label: "~", path: "/home/dev", clickable: true },
      { label: "Code", path: "/home/dev/Code", clickable: true },
      { label: "soramux", path: "/home/dev/Code/soramux", clickable: true },
    ]);

    expect(buildPathBreadcrumbs("/srv/repos/infra", "/home/dev", ["/srv/repos"])).toEqual([
      { label: "/", path: "/", clickable: false },
      { label: "srv", path: "/srv", clickable: false },
      { label: "repos", path: "/srv/repos", clickable: true },
      { label: "infra", path: "/srv/repos/infra", clickable: true },
    ]);
  });

  it("extracts path basenames and formats relative project recency", () => {
    expect(pathBasename("/home/dev/Code/soramux/")).toBe("soramux");
    expect(pathBasename("/")).toBe("/");

    const now = 1_700_000_000_000;
    expect(formatProjectRecency(0n, now)).toBe("");
    expect(formatProjectRecency(BigInt(now - 20_000), now)).toBe("just now");
    expect(formatProjectRecency(BigInt(now - 5 * 60_000), now)).toBe("5m ago");
    expect(formatProjectRecency(BigInt(now - 3 * 3_600_000), now)).toBe("3h ago");
    expect(formatProjectRecency(BigInt(now - 2 * 86_400_000), now)).toBe("2d ago");
    expect(formatProjectRecency(BigInt(now - 14 * 86_400_000), now)).toBe("2w ago");
  });

  it("localizes machine descriptions and project recency", () => {
    const selfRef = create(ClusterRefSchema, {
      clusterId: "local",
      displayName: "workstation",
      os: "linux",
    });
    applyLocaleLocally("zh");
    expect(buildMachineOptions(selfRef, [])[0]?.description).toBe("本机 · Linux");
    const now = 1_700_000_000_000;
    expect(formatProjectRecency(BigInt(now - 20_000), now)).toBe("刚刚");
    expect(formatProjectRecency(BigInt(now - 3 * 3_600_000), now)).toBe("3 小时前");
  });
});
