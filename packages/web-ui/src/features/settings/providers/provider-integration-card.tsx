// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  ApplyProviderIntegrationRequestSchema,
  IntegrationAction,
  IntegrationArtifactKind,
  IntegrationArtifactState,
  IntegrationScope,
  McpSurface,
  ToolIntegrationMode,
  UpdateAccountProfileRequestSchema,
  type IntegrationArtifactStatus,
  type ProviderIntegrationStatus,
} from "@soramux/proto-ts";
import Loader2 from "~icons/solar/refresh-circle-linear";
import { useState } from "react";
import {
  useApplyProviderIntegration,
  useProviderIntegration,
  useUpdateAccountProfile,
} from "../../../api/accounts";
import { describeConnectError } from "../../../api/errors";
import { Badge } from "../../../components/ui/badge";
import { Button } from "../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Field, NativeSelect } from "../../../components/ui/form";
import { m } from "../../../paraglide/messages.js";
import { SettingsCard, SettingsCardHeader, SettingsSectionLabel } from "../settings-panel";

const MODE_OPTIONS: readonly ToolIntegrationMode[] = [
  ToolIntegrationMode.UNSPECIFIED,
  ToolIntegrationMode.HYBRID,
  ToolIntegrationMode.MCP,
  ToolIntegrationMode.SKILL_CLI,
  ToolIntegrationMode.PROMPT_CLI,
  ToolIntegrationMode.DISABLED,
];

const SURFACE_OPTIONS: readonly McpSurface[] = [
  McpSurface.UNSPECIFIED,
  McpSurface.CORE,
  McpSurface.DEFERRED,
  McpSurface.ALL,
];

function modeLabel(mode: ToolIntegrationMode): string {
  switch (mode) {
    case ToolIntegrationMode.UNSPECIFIED:
      return m.settings_providers_integration_mode_auto();
    case ToolIntegrationMode.HYBRID:
      return m.settings_providers_integration_mode_hybrid();
    case ToolIntegrationMode.MCP:
      return m.settings_providers_integration_mode_mcp();
    case ToolIntegrationMode.SKILL_CLI:
      return m.settings_providers_integration_mode_skill_cli();
    case ToolIntegrationMode.PROMPT_CLI:
      return m.settings_providers_integration_mode_prompt_cli();
    case ToolIntegrationMode.DISABLED:
      return m.settings_providers_integration_mode_disabled();
  }
}

function surfaceLabel(surface: McpSurface): string {
  switch (surface) {
    case McpSurface.UNSPECIFIED:
      return m.settings_providers_integration_surface_auto();
    case McpSurface.CORE:
      return m.settings_providers_integration_surface_core();
    case McpSurface.DEFERRED:
      return m.settings_providers_integration_surface_deferred();
    case McpSurface.ALL:
      return m.settings_providers_integration_surface_all();
  }
}

function artifactStateLabel(state: IntegrationArtifactState): string {
  switch (state) {
    case IntegrationArtifactState.INSTALLED:
      return m.settings_providers_integration_state_installed();
    case IntegrationArtifactState.OUTDATED:
      return m.settings_providers_integration_state_outdated();
    case IntegrationArtifactState.MISSING:
      return m.settings_providers_integration_state_missing();
    case IntegrationArtifactState.UNMANAGED_CONFLICT:
      return m.settings_providers_integration_state_unmanaged_conflict();
    case IntegrationArtifactState.NOT_APPLICABLE:
      return m.settings_providers_integration_state_not_applicable();
    case IntegrationArtifactState.SKIPPED_HOST_OVERLAP:
      return m.settings_providers_integration_state_skipped_host_overlap();
    case IntegrationArtifactState.UNSPECIFIED:
      return m.settings_providers_integration_state_unspecified();
  }
}

function artifactStateTone(
  state: IntegrationArtifactState,
): "success" | "warning" | "destructive" | "muted" {
  switch (state) {
    case IntegrationArtifactState.INSTALLED:
      return "success";
    case IntegrationArtifactState.OUTDATED:
    case IntegrationArtifactState.MISSING:
      return "warning";
    case IntegrationArtifactState.UNMANAGED_CONFLICT:
      return "destructive";
    case IntegrationArtifactState.NOT_APPLICABLE:
    case IntegrationArtifactState.SKIPPED_HOST_OVERLAP:
    case IntegrationArtifactState.UNSPECIFIED:
      return "muted";
  }
}

function displayMode(mode: ToolIntegrationMode): ToolIntegrationMode {
  return MODE_OPTIONS.includes(mode) ? mode : ToolIntegrationMode.UNSPECIFIED;
}

function displaySurface(surface: McpSurface): McpSurface {
  return SURFACE_OPTIONS.includes(surface) ? surface : McpSurface.UNSPECIFIED;
}

function ArtifactRow({ artifact }: { readonly artifact: IntegrationArtifactStatus }) {
  const state = artifact.state as IntegrationArtifactState;
  return (
    <div className="flex min-h-10 items-center gap-3 border-t border-background px-4 py-1.5">
      <div className="min-w-0 flex-1">
        <p className="truncate text-[12px] leading-4 text-foreground">{artifact.name}</p>
        {artifact.path.length > 0 ? (
          <p className="truncate font-mono text-[10px] leading-4 text-tx3">{artifact.path}</p>
        ) : null}
        {artifact.detail.length > 0 ? (
          <p className="truncate text-[10px] leading-4 text-tx3">{artifact.detail}</p>
        ) : null}
      </div>
      <Badge variant={artifactStateTone(state)}>{artifactStateLabel(state)}</Badge>
    </div>
  );
}

function ArtifactGroup({
  title,
  artifacts,
}: {
  readonly title: string;
  readonly artifacts: readonly IntegrationArtifactStatus[];
}) {
  if (artifacts.length === 0) {
    return null;
  }
  return (
    <div>
      <div className="bg-s2 px-4 py-1.5">
        <SettingsSectionLabel>{title}</SettingsSectionLabel>
      </div>
      {artifacts.map((artifact, index) => (
        <ArtifactRow key={`${artifact.kind}-${artifact.name}-${index}`} artifact={artifact} />
      ))}
    </div>
  );
}

function profileSkills(artifacts: readonly IntegrationArtifactStatus[]) {
  return artifacts.filter((artifact) => artifact.kind === IntegrationArtifactKind.SKILL);
}

function cliShims(artifacts: readonly IntegrationArtifactStatus[]) {
  return artifacts.filter((artifact) => artifact.kind === IntegrationArtifactKind.CLI_SHIM);
}

function IntegrationControls({
  status,
  pending,
  onApply,
}: {
  readonly status: ProviderIntegrationStatus;
  readonly pending: boolean;
  readonly onApply: (mode: ToolIntegrationMode, surface: McpSurface) => void;
}) {
  const configuredMode = displayMode(status.configuredMode);
  const configuredSurface = displaySurface(status.configuredMcpSurface);
  const effectiveMode = displayMode(status.effectiveMode);
  const supportedModes = MODE_OPTIONS.filter(
    (mode) => mode === ToolIntegrationMode.UNSPECIFIED || status.supportedModes.includes(mode),
  );
  const showSurface =
    effectiveMode === ToolIntegrationMode.HYBRID || effectiveMode === ToolIntegrationMode.MCP;

  return (
    <div className="grid gap-3 sm:grid-cols-2">
      <Field
        label={m.settings_providers_integration_mode_aria()}
        htmlFor="provider-integration-mode"
      >
        <NativeSelect
          id="provider-integration-mode"
          value={String(configuredMode)}
          disabled={pending}
          onChange={(event) => {
            const mode = Number(event.target.value) as ToolIntegrationMode;
            onApply(mode, configuredSurface);
          }}
        >
          {supportedModes.map((mode) => (
            <option key={mode} value={String(mode)}>
              {modeLabel(mode)}
            </option>
          ))}
        </NativeSelect>
      </Field>
      {showSurface ? (
        <Field
          label={m.settings_providers_integration_surface_aria()}
          htmlFor="provider-integration-surface"
        >
          <NativeSelect
            id="provider-integration-surface"
            value={String(configuredSurface)}
            disabled={pending}
            onChange={(event) => {
              const surface = Number(event.target.value) as McpSurface;
              onApply(configuredMode, surface);
            }}
          >
            {SURFACE_OPTIONS.map((surface) => (
              <option key={surface} value={String(surface)}>
                {surfaceLabel(surface)}
              </option>
            ))}
          </NativeSelect>
        </Field>
      ) : null}
    </div>
  );
}

export interface ProviderIntegrationCardProps {
  readonly profileId: string;
}

export function ProviderIntegrationCard({ profileId }: ProviderIntegrationCardProps) {
  const integration = useProviderIntegration(profileId);
  const applyIntegration = useApplyProviderIntegration();
  const updateProfile = useUpdateAccountProfile();
  const [hostPreview, setHostPreview] = useState<ProviderIntegrationStatus | undefined>(undefined);
  const [hostPreviewOpen, setHostPreviewOpen] = useState(false);

  const status = integration.data;
  const pending = applyIntegration.isPending || updateProfile.isPending;
  const mutationError = applyIntegration.error ?? updateProfile.error;

  const applyMode = (mode: ToolIntegrationMode, surface: McpSurface) => {
    if (status === undefined) {
      return;
    }
    const currentMode = displayMode(status.configuredMode);
    const currentSurface = displaySurface(status.configuredMcpSurface);
    const surfaceChanged = surface !== currentSurface;
    if (mode === currentMode && !surfaceChanged) {
      return;
    }
    const resettingToAuto =
      mode === ToolIntegrationMode.UNSPECIFIED &&
      (currentMode !== ToolIntegrationMode.UNSPECIFIED ||
        (surfaceChanged && surface === McpSurface.UNSPECIFIED));
    if (resettingToAuto) {
      // APPLY_MODE treats an UNSPECIFIED mode as "keep the profile value"; resetting either
      // preference to auto-resolve goes through UpdateAccountProfile's optional fields.
      updateProfile.mutate(
        create(UpdateAccountProfileRequestSchema, {
          profileId,
          ...(mode !== currentMode ? { toolIntegrationMode: mode } : {}),
          ...(surfaceChanged ? { mcpSurface: surface } : {}),
        }),
      );
      return;
    }
    applyIntegration.mutate(
      create(ApplyProviderIntegrationRequestSchema, {
        profileId,
        action: IntegrationAction.APPLY_MODE,
        scope: IntegrationScope.PROFILE,
        mode,
        ...(surfaceChanged ? { mcpSurface: surface } : {}),
      }),
    );
  };

  const installRecommended = () => {
    applyIntegration.mutate(
      create(ApplyProviderIntegrationRequestSchema, {
        profileId,
        action: IntegrationAction.INSTALL_RECOMMENDED,
        scope: IntegrationScope.PROFILE,
      }),
    );
  };

  const previewHostInstall = () => {
    applyIntegration.mutate(
      create(ApplyProviderIntegrationRequestSchema, {
        profileId,
        action: IntegrationAction.INSTALL_RECOMMENDED,
        scope: IntegrationScope.HOST,
        dryRun: true,
      }),
      {
        onSuccess: (preview) => {
          setHostPreview(preview);
          setHostPreviewOpen(true);
        },
      },
    );
  };

  const confirmHostInstall = () => {
    applyIntegration.mutate(
      create(ApplyProviderIntegrationRequestSchema, {
        profileId,
        action: IntegrationAction.INSTALL_RECOMMENDED,
        scope: IntegrationScope.HOST,
      }),
      { onSuccess: () => setHostPreviewOpen(false) },
    );
  };

  const cleanManagedSkills = () => {
    applyIntegration.mutate(
      create(ApplyProviderIntegrationRequestSchema, {
        profileId,
        action: IntegrationAction.UNINSTALL,
        scope: IntegrationScope.PROFILE,
      }),
    );
  };

  return (
    <SettingsCard>
      <SettingsCardHeader
        title={m.settings_providers_integration_title()}
        description={m.settings_providers_integration_description()}
      />
      {integration.isPending ? (
        <p className="px-4 py-3 text-[12px] leading-4 text-tx3">
          {m.settings_providers_integration_loading()}
        </p>
      ) : null}
      {integration.isError ? (
        <div className="flex items-center gap-3 px-4 py-3">
          <p className="min-w-0 flex-1 text-[12px] leading-4 text-err">
            {m.settings_providers_integration_error_hint()}{" "}
            {describeConnectError(integration.error)}
          </p>
          <Button
            type="button"
            size="sm"
            onClick={() => {
              void integration.refetch();
            }}
          >
            {m.common_retry()}
          </Button>
        </div>
      ) : null}
      {status === undefined ? null : (
        <div className="flex flex-col gap-3 p-4">
          <div className="flex flex-col gap-1">
            <div className="flex flex-wrap items-center gap-2">
              <Badge variant="success">
                {m.settings_providers_integration_recommended()}{" "}
                {modeLabel(displayMode(status.recommendedMode))}
              </Badge>
              <p className="min-w-0 flex-1 text-[12px] leading-4 text-tx2">
                {status.recommendationReason}
              </p>
            </div>
            <p className="text-[12px] leading-4 text-tx3">
              {m.settings_providers_integration_effective({
                mode: modeLabel(displayMode(status.effectiveMode)),
              })}
            </p>
          </div>

          {status.hostOverlap ? (
            <p className="bg-s2 px-3 py-2 text-[11px] leading-4 text-warn">
              {m.settings_providers_integration_host_overlap()}
            </p>
          ) : null}

          {status.warnings.length > 0 ? (
            <div className="flex flex-col gap-1">
              <SettingsSectionLabel>
                {m.settings_providers_integration_warnings_title()}
              </SettingsSectionLabel>
              {status.warnings.map((warning) => (
                <p key={warning} className="text-[11px] leading-4 text-warn">
                  {warning}
                </p>
              ))}
            </div>
          ) : null}

          <IntegrationControls status={status} pending={pending} onApply={applyMode} />
          <p className="text-[11px] leading-4 text-tx3">
            {m.settings_providers_integration_apply_hint()}
          </p>

          {mutationError !== null && mutationError !== undefined ? (
            <p className="text-[11px] leading-4 text-err">{describeConnectError(mutationError)}</p>
          ) : null}

          {status.profileArtifacts.length === 0 && status.hostArtifacts.length === 0 ? (
            <p className="text-[12px] leading-4 text-tx3">
              {m.settings_providers_integration_empty()}
            </p>
          ) : null}

          <ArtifactGroup
            title={m.settings_providers_integration_artifact_profile()}
            artifacts={profileSkills(status.profileArtifacts)}
          />
          <ArtifactGroup
            title={m.settings_providers_integration_artifact_cli()}
            artifacts={cliShims(status.profileArtifacts)}
          />
          <ArtifactGroup
            title={m.settings_providers_integration_artifact_host()}
            artifacts={status.hostArtifacts}
          />

          <div className="flex flex-wrap items-center gap-2 border-t border-background pt-3">
            <Button
              type="button"
              size="sm"
              variant="primary"
              disabled={pending}
              onClick={installRecommended}
            >
              {pending ? <Loader2 className="size-3.5 animate-spin" /> : null}
              {pending
                ? m.settings_providers_integration_action_install_pending()
                : m.settings_providers_integration_action_install()}
            </Button>
            <Button type="button" size="sm" disabled={pending} onClick={previewHostInstall}>
              {pending
                ? m.settings_providers_integration_action_host_pending()
                : m.settings_providers_integration_action_host()}
            </Button>
            <Button
              type="button"
              size="sm"
              variant="ghost"
              disabled={pending}
              onClick={cleanManagedSkills}
            >
              {pending
                ? m.settings_providers_integration_action_clean_pending()
                : m.settings_providers_integration_action_clean()}
            </Button>
          </div>
          <p className="text-[10px] leading-4 text-tx3">
            {m.settings_providers_integration_action_host_hint()} ·{" "}
            {m.settings_providers_integration_action_clean_hint()}
          </p>
        </div>
      )}

      <Dialog open={hostPreviewOpen} onOpenChange={setHostPreviewOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{m.settings_providers_integration_host_preview_title()}</DialogTitle>
            <DialogDescription>
              {m.settings_providers_integration_host_preview_hint()}
            </DialogDescription>
          </DialogHeader>
          <div className="flex flex-col gap-1 px-6">
            <SettingsSectionLabel>
              {m.settings_providers_integration_planned_actions_title()}
            </SettingsSectionLabel>
            {hostPreview === undefined || hostPreview.plannedActions.length === 0 ? (
              <p className="text-[11px] leading-4 text-tx3">
                {m.settings_providers_integration_host_preview_empty()}
              </p>
            ) : (
              hostPreview.plannedActions.map((action) => (
                <p key={action} className="font-mono text-[11px] leading-4 text-tx2">
                  {action}
                </p>
              ))
            )}
          </div>
          {applyIntegration.isError ? (
            <p className="px-6 text-[11px] leading-4 text-err">
              {describeConnectError(applyIntegration.error)}
            </p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              disabled={applyIntegration.isPending}
              onClick={() => setHostPreviewOpen(false)}
            >
              {m.common_cancel()}
            </Button>
            <Button
              type="button"
              variant="primary"
              disabled={applyIntegration.isPending}
              onClick={confirmHostInstall}
            >
              {applyIntegration.isPending ? <Loader2 className="size-3.5 animate-spin" /> : null}
              {applyIntegration.isPending
                ? m.settings_providers_integration_action_host_pending()
                : m.settings_providers_integration_action_host_confirm()}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SettingsCard>
  );
}
