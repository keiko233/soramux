// SPDX-License-Identifier: AGPL-3.0-or-later

import type { AgentCapability, Session } from "@soramux/proto-ts";

export interface SessionModelChip {
  /** Model display name, or undefined when the session reports none. */
  readonly modelName: string | undefined;
  /** Effort display name, or undefined when the session reports none. */
  readonly effortName: string | undefined;
  /** True when the agent supports switching model/effort on a live session. */
  readonly switchable: boolean;
}

/**
 * Resolves what the session composer's model chip shows, mapping the
 * session's effective model / effort ids to the provider's display names
 * (falling back to the raw id when the capability catalog lacks it).
 */
export function describeSessionModel(
  session: Pick<Session, "modelId" | "reasoningEffort">,
  capability: Pick<AgentCapability, "models" | "efforts" | "supportsLiveModelSwitch"> | undefined,
): SessionModelChip {
  const modelId = session.modelId;
  const effortId = session.reasoningEffort;
  const modelName =
    modelId.length === 0
      ? undefined
      : (capability?.models.find((model) => model.id === modelId)?.name ?? modelId);
  const effortName =
    effortId.length === 0
      ? undefined
      : (capability?.efforts.find((effort) => effort.id === effortId)?.name ?? effortId);
  const switchable =
    capability !== undefined &&
    capability.supportsLiveModelSwitch &&
    (capability.models.length > 0 || capability.efforts.length > 0);
  return { modelName, effortName, switchable };
}
