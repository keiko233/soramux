// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ClusterRef, HostDirEntry, PeerNode, Project } from "@soramux/proto-ts";
import { LOCAL_CLUSTER_ID, normalizeClusterId } from "../../../../api/cluster-selection";
import { m } from "../../../../paraglide/messages.js";

export const NO_PROJECT_SENTINEL = "none";

export interface MachineOption {
  readonly clusterId: string;
  readonly displayName: string;
  readonly description: string;
  readonly online: boolean;
  readonly isLocal: boolean;
}

export interface PathBreadcrumb {
  readonly label: string;
  readonly path: string;
  readonly clickable: boolean;
}

function formatOsName(os: string): string {
  switch (os.toLowerCase()) {
    case "linux":
      return "Linux";
    case "macos":
    case "darwin":
      return "macOS";
    case "windows":
      return "Windows";
    default:
      return os;
  }
}

export function buildMachineOptions(
  selfRef: ClusterRef | undefined,
  peers: readonly PeerNode[],
): MachineOption[] {
  const localName = selfRef?.displayName || selfRef?.clusterId || m.common_this_machine();
  const localOs = selfRef?.os ? ` · ${formatOsName(selfRef.os)}` : "";
  const options: MachineOption[] = [
    {
      clusterId: LOCAL_CLUSTER_ID,
      displayName: localName,
      description: `${m.common_this_machine()}${localOs}`,
      online: true,
      isLocal: true,
    },
  ];

  const seen = new Set<string>([LOCAL_CLUSTER_ID]);
  for (const peer of peers) {
    const clusterId = normalizeClusterId(peer.ref?.clusterId);
    if (seen.has(clusterId)) {
      continue;
    }
    seen.add(clusterId);
    const displayName =
      peer.ref?.displayName || peer.ref?.clusterId || peer.endpointUrl || m.common_peer();
    const osPart = peer.ref?.os ? ` · ${formatOsName(peer.ref.os)}` : "";
    const statusPart = peer.online
      ? peer.rttMs > 0
        ? ` · ${peer.rttMs} ms`
        : ""
      : ` · ${m.common_offline()}`;
    options.push({
      clusterId,
      displayName,
      description: `${m.common_peer()}${osPart}${statusPart}`,
      online: peer.online,
      isLocal: false,
    });
  }

  return options;
}

export function isDirectPathQuery(query: string): boolean {
  const trimmed = query.trim();
  if (trimmed.length === 0) {
    return false;
  }
  return (
    trimmed.startsWith("/") ||
    trimmed === "~" ||
    trimmed.startsWith("~/") ||
    /^[a-zA-Z]:[\\/]/.test(trimmed)
  );
}

export function filterProjectsForPicker(
  projects: readonly Project[],
  options: {
    readonly clusterId?: string;
    readonly localSelfClusterId?: string;
    readonly query: string;
  },
): Project[] {
  const targetCluster =
    options.clusterId === undefined ? undefined : normalizeClusterId(options.clusterId);
  const query = options.query.trim().toLowerCase();

  return projects
    .filter((project) => {
      if (targetCluster !== undefined && project.clusterId.length > 0) {
        if (targetCluster === LOCAL_CLUSTER_ID) {
          const matchesLocal =
            project.clusterId === LOCAL_CLUSTER_ID ||
            (options.localSelfClusterId !== undefined &&
              project.clusterId === options.localSelfClusterId);
          if (!matchesLocal) {
            return false;
          }
        } else if (project.clusterId !== targetCluster) {
          return false;
        }
      }
      if (query.length === 0) {
        return true;
      }
      return (
        project.name.toLowerCase().includes(query) || project.repoRoot.toLowerCase().includes(query)
      );
    })
    .sort((left, right) => {
      if (left.lastUsedUnixMs !== right.lastUsedUnixMs) {
        return left.lastUsedUnixMs > right.lastUsedUnixMs ? -1 : 1;
      }
      return left.name.localeCompare(right.name);
    });
}

export function filterHostDirs(entries: readonly HostDirEntry[], query: string): HostDirEntry[] {
  const trimmed = query.trim();
  if (trimmed.length === 0 || isDirectPathQuery(trimmed)) {
    return [...entries];
  }
  const needle = trimmed.toLowerCase();
  return entries.filter(
    (entry) =>
      entry.name.toLowerCase().includes(needle) || entry.gitBranch.toLowerCase().includes(needle),
  );
}

function normalizePosixPath(path: string): string {
  const replaced = path.replace(/\\/g, "/");
  if (replaced === "/") {
    return "/";
  }
  return replaced.replace(/\/+$/, "");
}

function isWithinRoots(candidate: string, allowedRoots: readonly string[]): boolean {
  if (allowedRoots.length === 0) {
    return true;
  }
  const normalizedCandidate = normalizePosixPath(candidate);
  return allowedRoots.some((root) => {
    const normalizedRoot = normalizePosixPath(root);
    if (normalizedRoot === "/") {
      return normalizedCandidate.startsWith("/");
    }
    return (
      normalizedCandidate === normalizedRoot || normalizedCandidate.startsWith(`${normalizedRoot}/`)
    );
  });
}

export function buildPathBreadcrumbs(
  currentPath: string,
  homePath: string,
  allowedRoots: readonly string[],
): PathBreadcrumb[] {
  const normalizedCurrent = normalizePosixPath(currentPath);
  if (normalizedCurrent.length === 0) {
    return [];
  }
  const normalizedHome = normalizePosixPath(homePath);

  if (
    normalizedHome.length > 0 &&
    (normalizedCurrent === normalizedHome || normalizedCurrent.startsWith(`${normalizedHome}/`))
  ) {
    const crumbs: PathBreadcrumb[] = [
      {
        label: "~",
        path: normalizedHome,
        clickable: isWithinRoots(normalizedHome, allowedRoots),
      },
    ];
    const relative = normalizedCurrent.slice(normalizedHome.length).replace(/^\/+/, "");
    if (relative.length > 0) {
      const segments = relative.split("/").filter((segment) => segment.length > 0);
      let acc = normalizedHome;
      for (const segment of segments) {
        acc = `${acc}/${segment}`;
        crumbs.push({
          label: segment,
          path: acc,
          clickable: isWithinRoots(acc, allowedRoots),
        });
      }
    }
    return crumbs;
  }

  const startsWithSlash = normalizedCurrent.startsWith("/");
  const segments = normalizedCurrent.split("/").filter((segment) => segment.length > 0);
  const crumbs: PathBreadcrumb[] = [];
  if (startsWithSlash) {
    crumbs.push({
      label: "/",
      path: "/",
      clickable: isWithinRoots("/", allowedRoots),
    });
  }
  let acc = startsWithSlash ? "" : "";
  for (const segment of segments) {
    acc = acc.length === 0 ? (startsWithSlash ? `/${segment}` : segment) : `${acc}/${segment}`;
    crumbs.push({
      label: segment,
      path: acc,
      clickable: isWithinRoots(acc, allowedRoots),
    });
  }
  return crumbs;
}

export function pathBasename(path: string): string {
  const normalized = normalizePosixPath(path);
  if (normalized.length === 0 || normalized === "/") {
    return normalized;
  }
  const lastSlash = normalized.lastIndexOf("/");
  return lastSlash === -1 ? normalized : normalized.slice(lastSlash + 1);
}

export function formatProjectRecency(lastUsedUnixMs: bigint, nowMs: number): string {
  const timestamp = Number(lastUsedUnixMs);
  if (!Number.isFinite(timestamp) || timestamp <= 0) {
    return "";
  }
  const diffMs = Math.max(0, nowMs - timestamp);
  const minutes = Math.floor(diffMs / 60_000);
  if (minutes < 1) {
    return m.project_picker_recency_just_now();
  }
  if (minutes < 60) {
    return m.project_picker_recency_minutes({ count: minutes });
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return m.project_picker_recency_hours({ count: hours });
  }
  const days = Math.floor(hours / 24);
  if (days < 7) {
    return m.project_picker_recency_days({ count: days });
  }
  const weeks = Math.floor(days / 7);
  return m.project_picker_recency_weeks({ count: weeks });
}
