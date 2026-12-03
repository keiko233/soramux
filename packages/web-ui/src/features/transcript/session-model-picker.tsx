// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus, type Session } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import {
  useSetSessionMode,
  useSetSessionModel,
  useSetSessionRuntimeMode,
} from "../../api/sessions";
import { ModelEffortPicker } from "../model-picker/model-picker";
import type { ModelChoice } from "../model-picker/model-picker-types";
import {
  InteractionModePill,
  RuntimeModeSelect,
  type InteractionMode,
} from "../model-picker/composer-controls";
import { useInteractionModeShortcut } from "../model-picker/use-interaction-mode-shortcut";
import { m } from "../../paraglide/messages.js";
import { parseSessionModes, parseSessionModelConfig } from "./session-model";
import { buildSessionPickerData, type SessionPickerData } from "./session-model";

/**
 * Composer chip for a running session. Reuses the shared three-column
 * `ModelEffortPicker`, backed strictly by the session's own ACP config options;
 * it never consults the global capability cache (ADR 0009).
 */
export function SessionModelPicker({
  session,
  providerName,
  profileName = session.profileId.slice(0, 8),
  badge = undefined,
  disabled,
}: {
  readonly session: Session;
  readonly providerName: string;
  readonly profileName?: string;
  readonly badge?: string | undefined;
  readonly disabled: boolean;
}) {
  const setModel = useSetSessionModel();
  const setMode = useSetSessionMode();
  const setRuntimeMode = useSetSessionRuntimeMode();
  const terminal =
    session.status === SessionStatus.STOPPED ||
    session.status === SessionStatus.COMPLETED ||
    session.status === SessionStatus.FAILED;
  const modes = parseSessionModes(session.acpInitJson);
  const defaultAvailable = modes.modes.some((mode) => mode.id === "default");
  const planAvailable = modes.modes.some((mode) => mode.id === "plan");
  const interactionMode: InteractionMode =
    (session.currentModeId || modes.currentModeId) === "plan" ? "plan" : "default";
  const switchInteractionMode = (mode: InteractionMode) => {
    if (!modes.modes.some((entry) => entry.id === mode)) {
      return;
    }
    setMode.mutate({ sessionId: session.sessionId, modeId: mode });
  };
  useInteractionModeShortcut(
    interactionMode,
    switchInteractionMode,
    !terminal && defaultAvailable && planAvailable,
  );
  const config = parseSessionModelConfig(session.acpInitJson);
  const data: SessionPickerData = buildSessionPickerData({
    config,
    session: {
      provider: session.provider,
      providerId: session.providerId,
      profileId: session.profileId,
      modelId: session.modelId,
      reasoningEffort: session.reasoningEffort,
    },
    providerName,
    profileName,
    badge,
  });

  const apply = (choice: ModelChoice) => {
    setModel.mutate({
      sessionId: session.sessionId,
      modelId: choice.modelId,
      reasoningEffort: choice.effort,
    });
  };

  return (
    <span className="flex min-w-0 items-center gap-1">
      <ModelEffortPicker
        mode="session"
        triggerVariant="model"
        instances={data.instances}
        selected={data.selected}
        triggerProviderName={providerName}
        triggerProviderId={session.providerId}
        triggerProvider={session.provider}
        triggerBadge={badge}
        triggerModelName={data.modelName ?? m.composer_agent_default()}
        triggerEffortName={data.effortName}
        onSelect={apply}
        disabled={disabled || setModel.isPending || data.instances.length === 0}
        emptyHint={m.composer_model_list_hint()}
      />
      <InteractionModePill
        value={interactionMode}
        onChange={switchInteractionMode}
        defaultAvailable={defaultAvailable}
        planAvailable={planAvailable}
        disabled={terminal || setMode.isPending || !(defaultAvailable && planAvailable)}
      />
      <RuntimeModeSelect
        value={session.runtimeMode}
        onChange={(mode) =>
          setRuntimeMode.mutate({ sessionId: session.sessionId, runtimeMode: mode })
        }
        disabled={terminal}
        pending={setRuntimeMode.isPending}
      />
      {setModel.error ? (
        <span role="alert" className="px-1 text-[10px] text-err">
          {describeConnectError(setModel.error)}
        </span>
      ) : null}
      {setMode.error ? (
        <span role="alert" className="px-1 text-[10px] text-err">
          {describeConnectError(setMode.error)}
        </span>
      ) : null}
      {setRuntimeMode.error ? (
        <span role="alert" className="px-1 text-[10px] text-err">
          {describeConnectError(setRuntimeMode.error)}
        </span>
      ) : null}
    </span>
  );
}
