// SPDX-License-Identifier: AGPL-3.0-or-later

import { describe, expect, it } from "vitest";
import { AgentProvider } from "@soramux/proto-ts";
import {
  buildSessionPickerData,
  describeSessionModel,
  parseSessionModelConfig,
} from "./session-model";

const acpInitJson = JSON.stringify({
  configOptions: [
    {
      id: "llm_model",
      name: "Model",
      category: "model",
      type: "select",
      currentValue: "opus",
      options: [
        { value: "opus", name: "Opus 5.5", description: "Most capable" },
        { value: "sonnet", name: "Sonnet" },
      ],
    },
    {
      id: "effort_level",
      name: "Effort",
      category: "thought_level",
      type: "select",
      currentValue: "high",
      options: [
        {
          group: "all",
          name: "Levels",
          options: [
            { value: "low", name: "Low" },
            { value: "high", name: "High" },
          ],
        },
      ],
    },
  ],
});

describe("parseSessionModelConfig", () => {
  it("parses model and thought-level selects, including grouped choices", () => {
    const config = parseSessionModelConfig(acpInitJson);
    expect(config.model?.currentValue).toBe("opus");
    expect(config.model?.choices.map((choice) => choice.id)).toEqual(["opus", "sonnet"]);
    expect(config.model?.choices[0]?.description).toBe("Most capable");
    expect(config.effort?.currentValue).toBe("high");
    expect(config.effort?.choices.map((choice) => choice.id)).toEqual(["low", "high"]);
  });

  it("falls back to well-known uncategorized option ids", () => {
    const config = parseSessionModelConfig(
      JSON.stringify({
        configOptions: [
          {
            id: "model",
            name: "Model",
            type: "select",
            currentValue: "gpt-5-codex",
            options: [{ value: "gpt-5-codex", name: "GPT-5 Codex" }],
          },
          {
            id: "reasoning_effort",
            name: "Effort",
            type: "select",
            currentValue: "medium",
            options: [{ value: "medium", name: "Medium" }],
          },
        ],
      }),
    );
    expect(config.model?.choices[0]?.name).toBe("GPT-5 Codex");
    expect(config.effort?.choices[0]?.name).toBe("Medium");
  });

  it("ignores malformed JSON and non-select options", () => {
    expect(parseSessionModelConfig("{not-json")).toEqual({
      model: undefined,
      effort: undefined,
    });
    expect(
      parseSessionModelConfig(
        JSON.stringify({
          configOptions: [
            { id: "thinking", name: "Thinking", type: "boolean", currentValue: true },
          ],
        }),
      ),
    ).toEqual({ model: undefined, effort: undefined });
  });
});

describe("describeSessionModel", () => {
  it("maps ids to the live session's labels and allows switching", () => {
    expect(
      describeSessionModel({
        modelId: "opus",
        reasoningEffort: "high",
        acpInitJson,
      }),
    ).toEqual({
      modelName: "Opus 5.5",
      effortName: "High",
      switchable: true,
    });
  });

  it("falls back to raw ids not in the session config", () => {
    const chip = describeSessionModel({
      modelId: "custom-1",
      reasoningEffort: "",
      acpInitJson,
    });
    expect(chip.modelName).toBe("custom-1");
    expect(chip.effortName).toBeUndefined();
  });

  it("is read-only without advertised config options", () => {
    expect(
      describeSessionModel({ modelId: "", reasoningEffort: "", acpInitJson: "" }).switchable,
    ).toBe(false);
  });
});

describe("buildSessionPickerData", () => {
  it("maps the session's own config options without consulting global capabilities", () => {
    const data = buildSessionPickerData({
      config: parseSessionModelConfig(acpInitJson),
      session: {
        provider: AgentProvider.CLAUDE_CODE,
        providerId: "claude_code",
        profileId: "profile-an",
        modelId: "sonnet",
        reasoningEffort: "low",
      },
      providerName: "Claude Code",
      profileName: "anthropic work",
      badge: "AN",
    });

    expect(data.instances).toHaveLength(1);
    expect(data.instances[0]?.models.map((model) => model.modelId)).toEqual(["opus", "sonnet"]);
    expect(data.instances[0]?.badge).toBe("AN");
    expect(data.selected).toEqual({
      providerId: "claude_code",
      profileId: "profile-an",
      modelId: "sonnet",
      effort: "low",
    });
    expect(data.modelName).toBe("Sonnet");
    expect(data.effortName).toBe("Low");
  });

  it("keeps raw ids and renders no instances when the session advertises no models", () => {
    const data = buildSessionPickerData({
      config: parseSessionModelConfig(""),
      session: {
        provider: AgentProvider.CODEX,
        providerId: "codex",
        profileId: "",
        modelId: "gpt-5-codex",
        reasoningEffort: "medium",
      },
      providerName: "Codex",
      profileName: "",
      badge: undefined,
    });
    expect(data.instances).toEqual([]);
    expect(data.modelName).toBeUndefined();
    expect(data.effortName).toBe("medium");
  });
});
