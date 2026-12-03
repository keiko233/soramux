// SPDX-License-Identifier: AGPL-3.0-or-later

import { SessionStatus, type Session } from "@soramux/proto-ts";
import { describeConnectError } from "../../api/errors";
import { useSetSessionModel, useSetSessionRuntimeMode } from "../../api/sessions";
import { ModelEffortPicker } from "../model-picker/model-picker";
import type { ModelChoice } from "../model-picker/model-picker-types";
import { RuntimeModeSelect } from "../model-picker/composer-controls";
import { m } from "../../paraglide/messages.js";
import { parseSessionModelConfig } from "./session-model";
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
  const setRuntimeMode = useSetSessionRuntimeMode();
  const terminal =
    session.status === SessionStatus.STOPPED ||
    session.status === SessionStatus.COMPLETED ||
    session.status === SessionStatus.FAILED;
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
      {setRuntimeMode.error ? (
        <span role="alert" className="px-1 text-[10px] text-err">
          {describeConnectError(setRuntimeMode.error)}
        </span>
      ) : null}
    </span>
  );
}
