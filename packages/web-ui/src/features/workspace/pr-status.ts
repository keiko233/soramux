// SPDX-License-Identifier: AGPL-3.0-or-later

import type { GetPrStatusResponse } from "@soramux/proto-ts";

export type PrStatusTone = "running" | "warning" | "danger" | "info" | "neutral";

export type PrState = "OPEN" | "MERGED" | "CLOSED" | "UNKNOWN";
export type PrCiState = "passing" | "failing" | "pending" | "unknown";

export function normalizePrState(state: string): PrState {
  switch (state.trim().toUpperCase()) {
    case "OPEN":
    case "MERGED":
    case "CLOSED":
      return state.trim().toUpperCase() as PrState;
    default:
      return "UNKNOWN";
  }
}

export function normalizePrCiState(ciStatus: string): PrCiState {
  switch (ciStatus.trim().toLowerCase()) {
    case "passing":
    case "success":
    case "green":
      return "passing";
    case "failing":
    case "failure":
    case "failed":
    case "red":
      return "failing";
    case "pending":
    case "running":
    case "queued":
    case "in_progress":
      return "pending";
    default:
      return "unknown";
  }
}

export function prStateLabel(state: string): string {
  return normalizePrState(state);
}

export function prStateTone(state: string): PrStatusTone {
  switch (normalizePrState(state)) {
    case "OPEN":
      return "running";
    case "MERGED":
      return "info";
    case "CLOSED":
      return "danger";
    default:
      return "neutral";
  }
}

export function prCiLabel(ciStatus: string): string {
  const state = normalizePrCiState(ciStatus);
  return state === "unknown" ? "CI unknown" : `CI ${state}`;
}

export function prCiTone(ciStatus: string): PrStatusTone {
  switch (normalizePrCiState(ciStatus)) {
    case "passing":
      return "running";
    case "failing":
      return "danger";
    case "pending":
      return "warning";
    default:
      return "neutral";
  }
}

export function formatPrBadge(status: GetPrStatusResponse): string {
  return `#${status.prNumber} ${prStateLabel(status.state)} · ${prCiLabel(status.ciStatus)}`;
}
