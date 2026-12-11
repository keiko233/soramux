// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  RuntimeKind,
  RuntimeMode,
  SessionStatus,
  TaskTicketState,
  type RaceContenderStatus,
  type TaskTicket,
} from "@soramux/proto-ts";

export interface CronPreview {
  readonly valid: boolean;
  readonly summary: string;
}

export type TicketReadiness = "ready" | "blocked" | "active" | "completed" | "failed";

export interface TicketDagAnalysis {
  readonly valid: boolean;
  readonly error?: string;
  readonly topologicalOrder: readonly string[];
  readonly readinessById: Readonly<Record<string, TicketReadiness>>;
}

export interface RankedRaceContender {
  readonly rank: number;
  readonly contender: RaceContenderStatus;
}

const WEEKDAY_NAMES: Readonly<Record<number, string>> = {
  0: "Sun",
  1: "Mon",
  2: "Tue",
  3: "Wed",
  4: "Thu",
  5: "Fri",
  6: "Sat",
  7: "Sun",
};

const NAMED_MONTHS: Readonly<Record<string, number>> = {
  JAN: 1,
  FEB: 2,
  MAR: 3,
  APR: 4,
  MAY: 5,
  JUN: 6,
  JUL: 7,
  AUG: 8,
  SEP: 9,
  OCT: 10,
  NOV: 11,
  DEC: 12,
};

const NAMED_WEEKDAYS: Readonly<Record<string, number>> = {
  SUN: 0,
  MON: 1,
  TUE: 2,
  WED: 3,
  THU: 4,
  FRI: 5,
  SAT: 6,
};

function parseCronAtom(
  raw: string,
  min: number,
  max: number,
  aliases?: Readonly<Record<string, number>>,
): number | undefined {
  if (raw.length === 0) {
    return undefined;
  }
  const upper = raw.toUpperCase();
  if (aliases !== undefined && upper in aliases) {
    return aliases[upper];
  }
  if (!/^\d+$/.test(raw)) {
    return undefined;
  }
  const value = Number.parseInt(raw, 10);
  if (!Number.isInteger(value) || value < min || value > max) {
    return undefined;
  }
  return value;
}

function validateCronField(
  field: string,
  min: number,
  max: number,
  aliases?: Readonly<Record<string, number>>,
): boolean {
  if (field.length === 0) {
    return false;
  }
  for (const part of field.split(",")) {
    if (part.length === 0) {
      return false;
    }
    const slashParts = part.split("/");
    if (slashParts.length > 2) {
      return false;
    }
    const rangePart = slashParts[0] ?? "";
    const stepPart = slashParts[1];
    if (stepPart !== undefined) {
      if (!/^\d+$/.test(stepPart) || Number.parseInt(stepPart, 10) <= 0) {
        return false;
      }
    }
    if (rangePart === "*") {
      continue;
    }
    const dashParts = rangePart.split("-");
    if (dashParts.length === 2) {
      const start = parseCronAtom(dashParts[0] ?? "", min, max, aliases);
      const end = parseCronAtom(dashParts[1] ?? "", min, max, aliases);
      if (start === undefined || end === undefined || start > end) {
        return false;
      }
      continue;
    }
    if (dashParts.length > 2) {
      return false;
    }
    if (parseCronAtom(rangePart, min, max, aliases) === undefined) {
      return false;
    }
  }
  return true;
}

function formatDayOfWeekSummary(dowField: string): string {
  if (dowField === "*") {
    return "Every day";
  }
  if (dowField === "1-5") {
    return "Mon–Fri";
  }
  if (dowField === "0,6" || dowField === "6,0" || dowField === "6,7") {
    return "Weekends";
  }
  const single = parseCronAtom(dowField, 0, 7, NAMED_WEEKDAYS);
  if (single !== undefined) {
    return WEEKDAY_NAMES[single] ?? `DOW ${dowField}`;
  }
  return `DOW ${dowField}`;
}

/**
 * Validates a 5-field Cron expression and returns a concise human-readable preview.
 */
export function describeCronExpression(expr: string, timezone: string): CronPreview {
  const fields = expr.trim().split(/\s+/).filter(Boolean);
  if (fields.length !== 5) {
    return { valid: false, summary: "Expected 5 fields: minute hour dom month dow" };
  }
  const [minField = "", hourField = "", domField = "", monthField = "", dowField = ""] = fields;
  const ok =
    validateCronField(minField, 0, 59) &&
    validateCronField(hourField, 0, 23) &&
    validateCronField(domField, 1, 31) &&
    validateCronField(monthField, 1, 12, NAMED_MONTHS) &&
    validateCronField(dowField, 0, 7, NAMED_WEEKDAYS);

  if (!ok) {
    return { valid: false, summary: "Invalid 5-field cron value, range, or step" };
  }

  const tzLabel = timezone.trim().length > 0 ? timezone.trim() : "UTC";
  let timePart = `${minField} ${hourField}`;
  if (minField.startsWith("*/") && hourField === "*") {
    timePart = `Every ${minField.slice(2)}m`;
  } else if (/^\d+$/.test(minField) && /^\d+$/.test(hourField)) {
    timePart = `At ${hourField.padStart(2, "0")}:${minField.padStart(2, "0")}`;
  } else if (minField === "0" && hourField === "*") {
    timePart = "Hourly";
  }

  const dayPart =
    domField === "*" ? formatDayOfWeekSummary(dowField) : `DOM ${domField} · DOW ${dowField}`;
  const monthPart = monthField === "*" ? "" : ` · Month ${monthField}`;
  return {
    valid: true,
    summary: `${timePart} · ${dayPart}${monthPart} · ${tzLabel}`,
  };
}

/**
 * Client-side check mirroring the daemon's least-privilege unattended execution guard:
 * bare-metal `HOST` (or unspecified host default) cannot use `FULL_ACCESS`.
 */
export function isHostFullAccessBlocked(
  runtimeKind: RuntimeKind,
  runtimeMode: RuntimeMode,
): boolean {
  const isHost = runtimeKind === RuntimeKind.HOST || runtimeKind === RuntimeKind.UNSPECIFIED;
  return isHost && runtimeMode === RuntimeMode.FULL_ACCESS;
}

export type DagTicketInput = Pick<TaskTicket, "ticketId" | "dependsOnTicketIds" | "state">;

/**
 * Validates a `TaskSpec` ticket DAG for duplicate IDs, missing dependencies, and cycles,
 * computing topological execution order and per-ticket dependency readiness.
 */
export function analyzeTicketDag(tickets: readonly DagTicketInput[]): TicketDagAnalysis {
  const byId = new Map<string, DagTicketInput>();
  for (const ticket of tickets) {
    const id = ticket.ticketId.trim();
    if (id.length === 0) {
      return {
        valid: false,
        error: "Every ticket requires a non-empty ticket ID",
        topologicalOrder: [],
        readinessById: {},
      };
    }
    if (byId.has(id)) {
      return {
        valid: false,
        error: `Duplicate ticket ID "${id}"`,
        topologicalOrder: [],
        readinessById: {},
      };
    }
    byId.set(id, ticket);
  }

  const inDegree = new Map<string, number>();
  const dependents = new Map<string, string[]>();
  for (const id of byId.keys()) {
    inDegree.set(id, 0);
    dependents.set(id, []);
  }

  for (const [id, ticket] of byId.entries()) {
    const uniqueDeps = new Set(
      ticket.dependsOnTicketIds.map((dep) => dep.trim()).filter((dep) => dep.length > 0),
    );
    for (const dep of uniqueDeps) {
      if (dep === id) {
        return {
          valid: false,
          error: `Ticket "${id}" cannot depend on itself`,
          topologicalOrder: [],
          readinessById: {},
        };
      }
      if (!byId.has(dep)) {
        return {
          valid: false,
          error: `Ticket "${id}" depends on unknown ticket "${dep}"`,
          topologicalOrder: [],
          readinessById: {},
        };
      }
      inDegree.set(id, (inDegree.get(id) ?? 0) + 1);
      dependents.get(dep)?.push(id);
    }
  }

  const queue: string[] = [];
  for (const [id, deg] of inDegree.entries()) {
    if (deg === 0) {
      queue.push(id);
    }
  }

  const topologicalOrder: string[] = [];
  while (queue.length > 0) {
    const node = queue.shift();
    if (node === undefined) {
      break;
    }
    topologicalOrder.push(node);
    for (const child of dependents.get(node) ?? []) {
      const nextDeg = (inDegree.get(child) ?? 1) - 1;
      inDegree.set(child, nextDeg);
      if (nextDeg === 0) {
        queue.push(child);
      }
    }
  }

  if (topologicalOrder.length !== byId.size) {
    const cycleIds = [...inDegree.entries()].filter(([, deg]) => deg > 0).map(([id]) => id);
    return {
      valid: false,
      error: `Dependency cycle detected among: ${cycleIds.join(", ")}`,
      topologicalOrder: [],
      readinessById: {},
    };
  }

  const readinessById: Record<string, TicketReadiness> = {};
  for (const [id, ticket] of byId.entries()) {
    if (ticket.state === TaskTicketState.APPROVED) {
      readinessById[id] = "completed";
      continue;
    }
    if (ticket.state === TaskTicketState.FAILED) {
      readinessById[id] = "failed";
      continue;
    }
    if (
      ticket.state === TaskTicketState.IN_PROGRESS ||
      ticket.state === TaskTicketState.READY_FOR_REVIEW ||
      ticket.state === TaskTicketState.CHANGES_REQUESTED
    ) {
      readinessById[id] = "active";
      continue;
    }
    const depsApproved = ticket.dependsOnTicketIds
      .map((dep) => dep.trim())
      .filter((dep) => dep.length > 0)
      .every((dep) => byId.get(dep)?.state === TaskTicketState.APPROVED);
    readinessById[id] = depsApproved ? "ready" : "blocked";
  }

  return {
    valid: true,
    topologicalOrder,
    readinessById,
  };
}

/**
 * Picks a distinct cross-provider reviewer for a ticket so an agent does not self-review
 * whenever multiple providers are configured.
 */
export function suggestCrossProviderReviewer(
  assignedProviderId: string,
  availableProviderIds: readonly string[],
): string {
  const assigned = assignedProviderId.trim();
  const distinct = availableProviderIds.find(
    (id) => id.trim().length > 0 && id.trim() !== assigned,
  );
  if (distinct !== undefined) {
    return distinct.trim();
  }
  if (assigned === "claude_code") {
    return "codex";
  }
  if (assigned === "codex") {
    return "claude_code";
  }
  return assigned.length > 0 ? assigned : "codex";
}

function verificationTier(contender: RaceContenderStatus): number {
  if (contender.verificationExitCode === 0) {
    return 0;
  }
  if (contender.verificationExitCode === undefined) {
    return 1;
  }
  return 2;
}

function statusTier(status: SessionStatus): number {
  switch (status) {
    case SessionStatus.IDLE:
    case SessionStatus.STOPPED:
      return 0;
    case SessionStatus.RUNNING:
    case SessionStatus.STARTING:
    case SessionStatus.WAITING_ASK:
      return 1;
    case SessionStatus.FAILED:
      return 2;
    default:
      return 1;
  }
}

/**
 * Ranks parallel `RaceGroup` contenders for leaderboard display:
 * passing verification (`exit === 0`) > unsettled > failed verification, then healthy session
 * status, faster positive duration, lower API cost, and smaller diff churn.
 */
export function rankRaceContenders(
  contenders: readonly RaceContenderStatus[],
): RankedRaceContender[] {
  const sorted = [...contenders].sort((left, right) => {
    const verifyDiff = verificationTier(left) - verificationTier(right);
    if (verifyDiff !== 0) {
      return verifyDiff;
    }
    const stateDiff = statusTier(left.status) - statusTier(right.status);
    if (stateDiff !== 0) {
      return stateDiff;
    }
    const leftDur = left.durationMs > 0n ? Number(left.durationMs) : Number.MAX_SAFE_INTEGER;
    const rightDur = right.durationMs > 0n ? Number(right.durationMs) : Number.MAX_SAFE_INTEGER;
    if (leftDur !== rightDur) {
      return leftDur - rightDur;
    }
    if (left.estimatedApiUsd !== right.estimatedApiUsd) {
      return left.estimatedApiUsd - right.estimatedApiUsd;
    }
    const leftChurn = left.insertions + left.deletions;
    const rightChurn = right.insertions + right.deletions;
    return leftChurn - rightChurn;
  });

  return sorted.map((contender, index) => ({
    rank: index + 1,
    contender,
  }));
}

function slugSegment(input: string): string {
  const normalized = input
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9]+/g, "-")
    .replace(/^-+|-+$/g, "")
    .slice(0, 48)
    .replace(/-+$/g, "");
  return normalized.length > 0 ? normalized : "issue";
}

/**
 * Previews the `fix/<external_id>-<slug>` worktree branch created by `StartSessionFromIssue`.
 */
export function deriveIssueWorktreeBranch(externalId: string, title: string): string {
  return `fix/${slugSegment(externalId)}-${slugSegment(title)}`;
}
