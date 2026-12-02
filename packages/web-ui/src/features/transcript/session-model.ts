// SPDX-License-Identifier: AGPL-3.0-or-later

import type { Session } from "@soramux/proto-ts";

interface SessionModelChoice {
  readonly id: string;
  readonly name: string;
  readonly description: string;
}

export interface SessionModelConfig {
  readonly model:
    | {
        readonly currentValue: string;
        readonly choices: readonly SessionModelChoice[];
      }
    | undefined;
  readonly effort:
    | {
        readonly currentValue: string;
        readonly choices: readonly SessionModelChoice[];
      }
    | undefined;
}

export interface SessionModelChip {
  /** Model display name, or undefined when the session reports none. */
  readonly modelName: string | undefined;
  /** Effort display name, or undefined when the session reports none. */
  readonly effortName: string | undefined;
  /** True when the live session advertises model/effort config options. */
  readonly switchable: boolean;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function selectChoices(options: unknown): readonly SessionModelChoice[] {
  if (!Array.isArray(options)) {
    return [];
  }
  const choices: SessionModelChoice[] = [];
  for (const entry of options) {
    if (!isRecord(entry)) {
      continue;
    }
    if (typeof entry.value === "string" && typeof entry.name === "string") {
      choices.push({
        id: entry.value,
        name: entry.name,
        description: typeof entry.description === "string" ? entry.description : "",
      });
      continue;
    }
    if (!Array.isArray(entry.options)) {
      continue;
    }
    for (const child of entry.options) {
      if (isRecord(child) && typeof child.value === "string" && typeof child.name === "string") {
        choices.push({
          id: child.value,
          name: child.name,
          description: typeof child.description === "string" ? child.description : "",
        });
      }
    }
  }
  return choices;
}

function parseSelectOption(
  value: unknown,
): { currentValue: string; choices: readonly SessionModelChoice[] } | undefined {
  if (!isRecord(value) || value.type !== "select") {
    return undefined;
  }
  if (typeof value.currentValue !== "string") {
    return undefined;
  }
  return {
    currentValue: value.currentValue,
    choices: selectChoices(value.options),
  };
}

function categoryOf(option: Record<string, unknown>): string | undefined {
  if (typeof option.category === "string") {
    return option.category;
  }
  return undefined;
}

/**
 * Parses the running ACP session's own verbatim `configOptions` (stored in
 * `Session.acp_init_json`) into model/thought-level selectors. This deliberately
 * does not consult provider-wide capability caches: live switching must reflect
 * exactly what this session negotiated.
 */
export function parseSessionModelConfig(acpInitJson: string): SessionModelConfig {
  let parsed: unknown;
  try {
    parsed = JSON.parse(acpInitJson);
  } catch {
    return { model: undefined, effort: undefined };
  }
  if (!isRecord(parsed) || !Array.isArray(parsed.configOptions)) {
    return { model: undefined, effort: undefined };
  }

  let model: SessionModelConfig["model"];
  let effort: SessionModelConfig["effort"];
  for (const option of parsed.configOptions) {
    if (!isRecord(option)) {
      continue;
    }
    const category = categoryOf(option);
    if (category === "model" && model === undefined) {
      model = parseSelectOption(option);
    } else if (category === "thought_level" && effort === undefined) {
      effort = parseSelectOption(option);
    }
  }
  for (const option of parsed.configOptions) {
    if (!isRecord(option)) {
      continue;
    }
    const id = typeof option.id === "string" ? option.id : "";
    if (model === undefined && (id === "model" || id === "llm_model")) {
      model = parseSelectOption(option);
    }
    if (
      effort === undefined &&
      (id === "thought_level" || id === "reasoning_effort" || id === "effort")
    ) {
      effort = parseSelectOption(option);
    }
  }
  return { model, effort };
}

/**
 * Resolves what the session composer's model chip shows, mapping the live
 * session's effective model / effort ids to the labels advertised in its own
 * `configOptions` (falling back to the raw id when no label is available).
 */
export function describeSessionModel(
  session: Pick<Session, "modelId" | "reasoningEffort" | "acpInitJson">,
): SessionModelChip {
  const config = parseSessionModelConfig(session.acpInitJson);
  const modelId = session.modelId;
  const effortId = session.reasoningEffort;
  const modelName =
    modelId.length === 0
      ? undefined
      : (config.model?.choices.find((choice) => choice.id === modelId)?.name ?? modelId);
  const effortName =
    effortId.length === 0
      ? undefined
      : (config.effort?.choices.find((choice) => choice.id === effortId)?.name ?? effortId);
  const switchable = config.model !== undefined || config.effort !== undefined;
  return { modelName, effortName, switchable };
}
