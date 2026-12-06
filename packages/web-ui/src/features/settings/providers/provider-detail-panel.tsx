// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AdapterInstallState,
  AgentProvider,
  AgentTransport,
  CreateSessionRequestSchema,
  DeleteAccountProfileRequestSchema,
  ResolutionSource,
  RuntimeKind,
  UpdateAccountProfileRequestSchema,
  type AccountProfile,
} from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import ArrowUp from "~icons/solar/arrow-up-linear";
import ChevronDown from "~icons/solar/alt-arrow-down-linear";
import Eye from "~icons/solar/eye-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Plus from "~icons/solar/add-linear";
import RotateCcw from "~icons/solar/rotate-anticlockwise-linear";
import Terminal from "~icons/solar/code-square-linear";
import Trash2 from "~icons/solar/trash-bin-trash-linear";
import {
  adapterInstallRequest,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  useAdapterInstallJob,
} from "../../../api/adapter-installs";
import {
  useCheckAccountStatus,
  useDeleteAccountProfile,
  useUpdateAccountProfile,
} from "../../../api/accounts";
import {
  useAgentCapabilities,
  useInstallAgentAdapter,
  useProfileCapabilities,
} from "../../../api/cluster";
import { describeConnectError } from "../../../api/errors";
import { useCreateSession } from "../../../api/sessions";
import { AgentLogo } from "../../../components/agent-logo";
import { Badge } from "../../../components/ui/badge";
import { Button } from "../../../components/ui/button";
import { cn } from "../../../components/ui/cn";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Field, TextInput } from "../../../components/ui/form";
import { Switch } from "../../../components/ui/switch";
import { useHiddenModels } from "../../model-picker/use-hidden-models";
import { hiddenModelKey } from "../../model-picker/model-visibility";
import { m } from "../../../paraglide/messages.js";
import { getActiveLocale } from "../../../platform/locale";
import { invalidateAcrossWindows } from "../../../platform/use-window-lifecycle";
import { getWindowBus } from "../../../platform/window-bus";
import {
  SettingsCard,
  SettingsCardHeader,
  SettingsSectionLabel,
  SettingsToggleRow,
  StatusPill,
} from "../settings-panel";
import {
  formatRelativeCheck,
  homeDirLabel,
  homeDirPlaceholder,
  isHostHomeMode,
  profileProviderId,
  profileVersion,
  providerStatusView,
  type ProviderStatusView,
} from "./provider-display";
import { ProviderIntegrationCard } from "./provider-integration-card";

interface EnvRow {
  readonly id: number;
  readonly key: string;
  readonly value: string;
}

interface ProfileForm {
  readonly name: string;
  readonly shortBadge: string;
  readonly executablePath: string;
  readonly providerHomeDir: string;
  readonly isolatedConfigDir: string;
  readonly useHostHome: boolean;
  readonly launchArgs: string;
  readonly usageAccessEnabled: boolean;
  readonly envRows: readonly EnvRow[];
}

let envRowId = 0;

function nextEnvRowId(): number {
  envRowId += 1;
  return envRowId;
}

function formFromProfile(profile: AccountProfile): ProfileForm {
  return {
    name: profile.name,
    shortBadge: profile.shortBadge,
    executablePath: profile.executablePath,
    providerHomeDir: profile.providerHomeDir,
    isolatedConfigDir: profile.isolatedConfigDir,
    useHostHome: isHostHomeMode(profile.isolatedConfigDir, profile.providerHomeDir),
    launchArgs: profile.launchArgs.join(" "),
    usageAccessEnabled: profile.usageAccessEnabled,
    envRows: Object.entries(profile.extraEnv)
      .sort(([left], [right]) => left.localeCompare(right))
      .map(([key, value]) => ({ id: nextEnvRowId(), key, value })),
  };
}

function splitArgs(raw: string): string[] {
  return raw.trim().length === 0 ? [] : raw.trim().split(/\s+/u);
}

function envFromRows(rows: readonly EnvRow[]): Record<string, string> {
  const env: Record<string, string> = {};
  for (const row of rows) {
    const key = row.key.trim();
    if (key.length === 0) {
      continue;
    }
    env[key] = row.value;
  }
  return env;
}

function isSensitiveEnvKey(key: string): boolean {
  const upper = key.toUpperCase();
  return upper.includes("KEY") || upper.includes("TOKEN") || upper.includes("SECRET");
}

function isDirtyForm(form: ProfileForm, baseline: ProfileForm): boolean {
  const formEnv = Object.entries(envFromRows(form.envRows)).sort(([left], [right]) =>
    left.localeCompare(right),
  );
  const baselineEnv = Object.entries(envFromRows(baseline.envRows)).sort(([left], [right]) =>
    left.localeCompare(right),
  );
  return (
    form.name.trim() !== baseline.name.trim() ||
    form.shortBadge.trim() !== baseline.shortBadge.trim() ||
    form.executablePath.trim() !== baseline.executablePath.trim() ||
    form.providerHomeDir.trim() !== baseline.providerHomeDir.trim() ||
    form.isolatedConfigDir.trim() !== baseline.isolatedConfigDir.trim() ||
    form.useHostHome !== baseline.useHostHome ||
    form.launchArgs.trim() !== baseline.launchArgs.trim() ||
    form.usageAccessEnabled !== baseline.usageAccessEnabled ||
    JSON.stringify(formEnv) !== JSON.stringify(baselineEnv)
  );
}

function resolutionBadge(
  acpAvailable: boolean,
  resolutionSource: ResolutionSource,
): { readonly label: string; readonly variant: "success" | "muted" | "warning" } {
  if (acpAvailable) {
    return { label: m.settings_providers_acp_ready(), variant: "success" };
  }
  if (resolutionSource === ResolutionSource.UNAVAILABLE) {
    return { label: m.settings_providers_acp_missing(), variant: "muted" };
  }
  return { label: m.settings_providers_acp_missing(), variant: "warning" };
}

function statusTone(status: ProviderStatusView): "ok" | "warn" | "err" | "idle" {
  switch (status.kind) {
    case "authenticated":
      return "ok";
    case "unauthenticated":
      return "warn";
    case "error":
      return "err";
    case "disabled":
      return "idle";
  }
}

function providerLabel(providerId: string): string {
  if (providerId.includes("claude")) return "Claude Code";
  if (providerId.includes("codex")) return "Codex";
  if (providerId.includes("opencode")) return "OpenCode";
  if (providerId.includes("antigravity")) return "Antigravity";
  if (providerId.includes("cursor")) return "Cursor";
  return providerId;
}

function StatusBanner({
  profile,
  status,
  checking,
  onCheck,
}: {
  readonly profile: AccountProfile;
  readonly status: ProviderStatusView;
  readonly checking: boolean;
  readonly onCheck: () => void;
}) {
  const errorMessage = profile.status?.errorMessage;
  return (
    <div className="flex flex-col gap-2">
      <div className="flex flex-wrap items-center gap-x-2.5 gap-y-2">
        <StatusPill tone={statusTone(status)}>{statusLabel(status)}</StatusPill>
        {status.kind === "authenticated" ? (
          <span className="text-[13px] leading-5 text-tx2">
            {status.identity !== undefined && status.tier !== undefined
              ? m.settings_providers_identity_tier({
                  identity: status.identity,
                  tier: status.tier,
                })
              : status.identity !== undefined
                ? m.settings_providers_identity({ identity: status.identity })
                : status.tier !== undefined
                  ? `${m.settings_providers_identity_unknown()} · ${status.tier}`
                  : m.settings_providers_identity_unknown()}
          </span>
        ) : null}
        <span className="flex-1" />
        <Button type="button" size="sm" disabled={checking} onClick={onCheck}>
          {checking ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <RotateCcw className="size-3.5" />
          )}
          {m.settings_providers_check_now()}
        </Button>
      </div>
      {status.kind === "unauthenticated" && status.checked === false ? (
        <p className="text-[13px] leading-5 text-tx3">{m.settings_providers_never_checked()}</p>
      ) : null}
      {status.kind === "unauthenticated" && status.checked !== false ? (
        <p className="text-[13px] leading-5 text-tx2">
          {m.settings_providers_status_unauthenticated_hint()}
        </p>
      ) : null}
      {status.kind === "disabled" ? (
        <p className="text-[13px] leading-5 text-tx3">
          {m.settings_providers_status_disabled_hint()}
        </p>
      ) : null}
      {status.kind === "error" ? (
        <p className="text-[13px] leading-5 text-err">
          {errorMessage !== undefined && errorMessage.length > 0
            ? m.settings_providers_status_error_hint({ message: errorMessage })
            : m.settings_providers_status_error_generic()}
        </p>
      ) : null}
    </div>
  );
}

function statusLabel(status: ProviderStatusView): string {
  switch (status.kind) {
    case "authenticated":
      return m.settings_providers_status_authenticated();
    case "unauthenticated":
      return m.settings_providers_status_unauthenticated();
    case "disabled":
      return m.settings_providers_status_disabled();
    case "error":
      return m.settings_providers_status_error();
  }
}

function AcpAdapterRow({
  providerId,
  acpAvailable,
  resolutionSource,
  installHint,
}: {
  readonly providerId: string;
  readonly acpAvailable: boolean;
  readonly resolutionSource: ResolutionSource;
  readonly installHint: string;
}) {
  const installAdapter = useInstallAgentAdapter();
  const job = useAdapterInstallJob(providerId);
  const running = job !== undefined && !isTerminalAdapterInstallState(job.state);
  const request = adapterInstallRequest(providerId);
  const badge = resolutionBadge(acpAvailable, resolutionSource);
  const showInstall = !acpAvailable && request !== undefined;

  return (
    <div className="flex flex-wrap items-center gap-2.5">
      <SettingsSectionLabel className="flex-1">
        {m.settings_providers_acp_title()}
      </SettingsSectionLabel>
      <Badge variant={badge.variant}>{badge.label}</Badge>
      {showInstall ? (
        <Button
          type="button"
          size="sm"
          disabled={installAdapter.isPending || running}
          onClick={() => {
            installAdapter.mutate(request, {
              onSuccess: () => invalidateAcrossWindows("cluster"),
            });
          }}
        >
          {running || installAdapter.isPending ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : null}
          {running || installAdapter.isPending
            ? m.settings_providers_acp_installing()
            : m.settings_providers_acp_install()}
        </Button>
      ) : null}
      {job !== undefined ? (
        <span
          className={cn(
            "text-[11px]",
            job.state === AdapterInstallState.FAILED ? "text-err" : "text-tx3",
          )}
        >
          {adapterInstallStateLabel(job.state)}
          {job.message.length > 0 ? ` · ${job.message}` : ""}
        </span>
      ) : null}
      {!acpAvailable && installHint.length > 0 ? (
        <span className="basis-full text-[11px] leading-4 text-warn">
          {m.settings_providers_acp_install_hint()}
        </span>
      ) : null}
      {installAdapter.isError ? (
        <span className="basis-full text-[11px] text-err">
          {describeConnectError(installAdapter.error)}
        </span>
      ) : null}
    </div>
  );
}

function TerminalLoginButton({ profile }: { readonly profile: AccountProfile }) {
  const createSession = useCreateSession();
  const [error, setError] = useState<string | undefined>(undefined);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex flex-wrap items-center gap-4 bg-s2 px-4 py-3.5">
        <Terminal className="size-5 shrink-0 text-ac" aria-hidden="true" />
        <div className="min-w-0 flex-1">
          <p className="text-[13px] leading-5 font-medium text-foreground">
            {m.settings_providers_sign_in_terminal()}
          </p>
          <p className="text-[12px] leading-4 text-tx3">
            {m.settings_providers_sign_in_terminal_hint()}
          </p>
        </div>
        <Button
          type="button"
          size="sm"
          variant="primary"
          disabled={createSession.isPending}
          onClick={() => {
            setError(undefined);
            createSession.mutate(
              create(CreateSessionRequestSchema, {
                title: "",
                provider: AgentProvider.CUSTOM,
                providerId: "terminal",
                profileId: profile.profileId,
                transport: AgentTransport.TERMINAL,
                runtimeKind: RuntimeKind.HOST,
                projectId: "",
                createWorktree: false,
                initialPrompt: "",
                customCommand: "",
                modelId: "",
                reasoningEffort: "",
              }),
              {
                onSuccess: (session) => {
                  invalidateAcrossWindows("sessions");
                  const bus = getWindowBus();
                  bus.publish({
                    type: "session:open",
                    sessionId: session.sessionId,
                    clusterId: session.clusterId,
                    sourceId: bus.sourceId,
                  });
                },
                onError: (submitError) => setError(describeConnectError(submitError)),
              },
            );
          }}
        >
          {createSession.isPending ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <Terminal className="size-3.5" />
          )}
          {createSession.isPending
            ? m.settings_providers_sign_in_terminal_pending()
            : m.settings_providers_sign_in_terminal()}
        </Button>
      </div>
      {error !== undefined ? <p className="text-[11px] text-err">{error}</p> : null}
    </div>
  );
}

function EnvEditor({
  rows,
  onChange,
}: {
  readonly rows: readonly EnvRow[];
  readonly onChange: (rows: readonly EnvRow[]) => void;
}) {
  return (
    <div className="flex flex-col gap-1.5">
      {rows.length === 0 ? (
        <p className="text-[11px] text-tx3">{m.settings_providers_env_empty()}</p>
      ) : null}
      {rows.map((row, index) => (
        <div key={row.id} className="flex items-center gap-1.5">
          <TextInput
            value={row.key}
            aria-label={m.settings_providers_env_key()}
            placeholder={m.settings_providers_env_key()}
            className="h-7 flex-1 font-mono text-[11px]"
            onChange={(event) => {
              const key = event.target.value;
              onChange(
                rows.map((item, itemIndex) => (itemIndex === index ? { ...item, key } : item)),
              );
            }}
          />
          <TextInput
            value={row.value}
            type={isSensitiveEnvKey(row.key) ? "password" : "text"}
            autoComplete="off"
            aria-label={m.settings_providers_env_value()}
            placeholder={m.settings_providers_env_value()}
            className="h-7 flex-[1.4] font-mono text-[11px]"
            onChange={(event) => {
              const value = event.target.value;
              onChange(
                rows.map((item, itemIndex) => (itemIndex === index ? { ...item, value } : item)),
              );
            }}
          />
          <Button
            type="button"
            size="icon-sm"
            variant="ghost"
            aria-label={m.settings_providers_env_remove()}
            onClick={() => onChange(rows.filter((_item, itemIndex) => itemIndex !== index))}
          >
            <Trash2 className="size-3.5" />
          </Button>
        </div>
      ))}
      <div className="flex flex-wrap items-center justify-between gap-2">
        <Button
          type="button"
          size="sm"
          variant="ghost"
          onClick={() => onChange([...rows, { id: nextEnvRowId(), key: "", value: "" }])}
        >
          <Plus className="size-3.5" />
          {m.settings_providers_env_add()}
        </Button>
        <span className="text-[10px] text-tx3">{m.settings_providers_env_sensitive_hint()}</span>
      </div>
    </div>
  );
}

export interface ProviderDetailPanelProps {
  readonly profile: AccountProfile;
  readonly onDeleted: (profileId: string) => void;
}

export function ProviderDetailPanel({ profile, onDeleted }: ProviderDetailPanelProps) {
  const providerId = profileProviderId(profile);
  const [form, setForm] = useState<ProfileForm>(() => formFromProfile(profile));
  const [baseline, setBaseline] = useState<ProfileForm>(() => formFromProfile(profile));
  const [envOpen, setEnvOpen] = useState(false);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [wipeConfigDir, setWipeConfigDir] = useState(false);
  const [now] = useState(() => Date.now());

  const updateProfile = useUpdateAccountProfile();
  const deleteProfile = useDeleteAccountProfile();
  const checkStatus = useCheckAccountStatus();
  const capabilities = useProfileCapabilities(profile.provider, providerId, profile.profileId);
  const catalogCapabilities = useAgentCapabilities();
  const capability = useMemo(
    () =>
      capabilities.data?.agents.find((agent) => agent.providerId === providerId) ??
      catalogCapabilities.data?.agents.find((agent) => agent.providerId === providerId),
    [capabilities.data, catalogCapabilities.data, providerId],
  );

  const dirty = isDirtyForm(form, baseline);
  const status = providerStatusView(profile);
  const version = profileVersion(profile);
  const badgeTooLong = form.shortBadge.trim().length > 4;
  const nameInvalid = form.name.trim().length === 0;
  const checkedLabel = formatRelativeCheck(
    profile.status?.lastCheckedUnixMs !== undefined
      ? Number(profile.status.lastCheckedUnixMs)
      : undefined,
    now,
    getActiveLocale(),
  );
  const providerName = capability?.displayName || providerLabel(providerId);
  const models = capability?.models ?? [];
  const { hidden: hiddenModels, setHidden: setHiddenModels } = useHiddenModels();
  const modelKeys = models.map((model) => hiddenModelKey(providerId, profile.profileId, model.id));
  const hiddenCount = modelKeys.filter((key) => hiddenModels.has(key)).length;

  const reset = () => {
    setForm(baseline);
  };

  const save = () => {
    if (!dirty || nameInvalid || badgeTooLong || updateProfile.isPending) {
      return;
    }
    const hostHome = form.useHostHome
      ? form.providerHomeDir.trim() || homeDirPlaceholder(providerId)
      : undefined;
    updateProfile.mutate(
      create(UpdateAccountProfileRequestSchema, {
        profileId: profile.profileId,
        name: form.name.trim(),
        shortBadge: form.shortBadge.trim(),
        usageAccessEnabled: form.usageAccessEnabled,
        executablePath: form.executablePath.trim(),
        providerHomeDir: hostHome ?? form.providerHomeDir.trim(),
        // Leaving host mode resets to the daemon-managed isolated dir.
        isolatedConfigDir: hostHome ?? (baseline.useHostHome ? "" : form.isolatedConfigDir.trim()),
        replaceLaunchArgs: true,
        launchArgs: splitArgs(form.launchArgs),
        replaceExtraEnv: true,
        extraEnv: envFromRows(form.envRows),
      }),
      {
        onSuccess: (updated) => {
          const next = formFromProfile(updated);
          setForm(next);
          setBaseline(next);
          invalidateAcrossWindows("accounts");
        },
      },
    );
  };

  return (
    <div className="flex min-h-0 min-w-0 flex-1 flex-col">
      <div className="flex items-center gap-3 px-4 pt-5 pb-4 sm:px-7">
        <span className="flex size-9 shrink-0 items-center justify-center bg-s3">
          <AgentLogo providerId={providerId} provider={profile.provider} className="size-[23px]" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="truncate text-[16px] leading-6 font-semibold text-foreground">
            {profile.name}
          </p>
          <p className="truncate text-[12px] leading-4 text-tx3">
            {m.settings_providers_instance_label({ provider: providerName })}
            {version !== undefined ? ` · ${version}` : ""}
          </p>
        </div>
        {profile.status?.updateAvailable === true ? (
          <Badge variant="warning">
            <ArrowUp className="size-2.5" aria-hidden="true" />
            {m.settings_providers_update_available()}
          </Badge>
        ) : null}
        <span className="text-[12px] leading-4 text-tx3">
          {profile.enabled
            ? m.settings_providers_enabled()
            : m.settings_providers_status_disabled()}
        </span>
        <Switch
          checked={profile.enabled}
          aria-label={m.settings_providers_enable_aria({ name: profile.name })}
          disabled={updateProfile.isPending}
          onCheckedChange={(checked) => {
            updateProfile.mutate(
              { profileId: profile.profileId, enabled: checked },
              { onSuccess: () => invalidateAcrossWindows("accounts") },
            );
          }}
        />
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="flex flex-col gap-4 px-4 pb-6 sm:px-7">
          {status.kind === "disabled" ? (
            <div className="flex items-center gap-3 bg-s2 px-4 py-2.5 text-[13px] leading-5 text-tx2">
              <Eye className="size-4 shrink-0 text-ac" aria-hidden="true" />
              <span>{m.settings_providers_status_disabled_hint()}</span>
            </div>
          ) : null}

          <div className="flex flex-col gap-3 bg-s1 p-4">
            <div className="flex flex-wrap items-center gap-2.5">
              <SettingsSectionLabel className="flex-1">
                {m.settings_providers_status_section()}
              </SettingsSectionLabel>
              {checkedLabel !== undefined ? (
                <span className="text-[12px] leading-4 text-tx3">
                  {m.settings_providers_checked_at({ time: checkedLabel })}
                </span>
              ) : null}
            </div>
            <StatusBanner
              profile={profile}
              status={status}
              checking={checkStatus.isPending}
              onCheck={() => checkStatus.mutate({ profileId: profile.profileId, force: true })}
            />
            <div className="h-px bg-background" />
            <AcpAdapterRow
              providerId={providerId}
              acpAvailable={capability?.acpAvailable ?? false}
              resolutionSource={capability?.resolutionSource ?? ResolutionSource.UNSPECIFIED}
              installHint={capability?.installHint ?? ""}
            />
            {status.kind !== "authenticated" ? <TerminalLoginButton profile={profile} /> : null}
            {capabilities.isError ? (
              <p className="text-[11px] text-err">{describeConnectError(capabilities.error)}</p>
            ) : null}
            {checkStatus.isError ? (
              <p className="text-[11px] text-err">{describeConnectError(checkStatus.error)}</p>
            ) : null}
          </div>

          <SettingsCard>
            <SettingsCardHeader
              title={m.settings_providers_models_title()}
              description={m.settings_providers_models_description()}
            />
            {models.length === 0 ? (
              <p className="px-4 py-3 text-[12px] leading-4 text-tx3">
                {m.settings_providers_models_empty()}
              </p>
            ) : (
              <div>
                <div className="flex min-h-9 items-center gap-3 border-t border-background px-4 py-1.5">
                  <p className="min-w-0 flex-1 text-[12px] leading-4 text-tx3">
                    {m.settings_providers_models_summary({
                      total: models.length,
                      hidden: hiddenCount,
                    })}
                  </p>
                  <Button
                    type="button"
                    variant="ghost"
                    size="xs"
                    onClick={() => setHiddenModels(modelKeys, hiddenCount < models.length)}
                  >
                    {hiddenCount < models.length
                      ? m.settings_providers_models_disable_all()
                      : m.settings_providers_models_enable_all()}
                  </Button>
                </div>
                {models.map((model) => {
                  const key = hiddenModelKey(providerId, profile.profileId, model.id);
                  const enabled = !hiddenModels.has(key);
                  return (
                    <div
                      key={model.id}
                      className="flex min-h-12 items-center gap-3 border-t border-background px-4 py-2"
                    >
                      <div className={cn("min-w-0 flex-1", !enabled && "opacity-50")}>
                        <p className="truncate text-[13px] leading-5 font-medium text-foreground">
                          {model.name || model.id}
                        </p>
                        <p className="truncate font-mono text-[11px] leading-4 text-tx3">
                          {model.id}
                        </p>
                      </div>
                      {model.id === capability?.defaultModelId ? (
                        <span className="inline-flex h-5 shrink-0 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-tx2">
                          {m.settings_providers_default_model()}
                        </span>
                      ) : null}
                      <Switch
                        checked={enabled}
                        aria-label={m.settings_providers_model_toggle_aria({
                          name: model.name || model.id,
                        })}
                        onCheckedChange={(checked) => setHiddenModels([key], !checked)}
                      />
                    </div>
                  );
                })}
              </div>
            )}
          </SettingsCard>

          <SettingsCard>
            <SettingsCardHeader
              title={m.settings_providers_runtime_section()}
              description={m.settings_providers_runtime_description()}
            />
            <div className="flex flex-col gap-3 p-4">
              <div className="grid gap-3 sm:grid-cols-[minmax(0,1fr)_5rem]">
                <Field
                  label={m.settings_providers_name_label()}
                  htmlFor="provider-detail-name"
                  error={nameInvalid ? m.settings_providers_name_required() : undefined}
                >
                  <TextInput
                    id="provider-detail-name"
                    value={form.name}
                    onChange={(event) => setForm({ ...form, name: event.target.value })}
                    className="h-7 text-[13px]"
                  />
                </Field>
                <Field
                  label={m.settings_providers_badge_label()}
                  htmlFor="provider-detail-badge"
                  error={badgeTooLong ? m.settings_providers_badge_too_long() : undefined}
                  hint={m.settings_providers_badge_hint()}
                >
                  <TextInput
                    id="provider-detail-badge"
                    value={form.shortBadge}
                    maxLength={4}
                    onChange={(event) => setForm({ ...form, shortBadge: event.target.value })}
                    className="h-7 text-[13px]"
                  />
                </Field>
              </div>
              <Field
                label={m.settings_providers_executable_label()}
                htmlFor="provider-detail-executable"
                hint={m.settings_providers_executable_hint()}
              >
                <TextInput
                  id="provider-detail-executable"
                  value={form.executablePath}
                  onChange={(event) => setForm({ ...form, executablePath: event.target.value })}
                  placeholder={m.settings_providers_executable_placeholder()}
                  className="h-7 font-mono text-[12px]"
                />
              </Field>
              <label className="flex items-start justify-between gap-3">
                <span className="min-w-0">
                  <span className="block text-[13px] leading-5 font-medium text-foreground">
                    {m.settings_providers_host_mode_label()}
                  </span>
                  <span className="block text-[12px] leading-4 text-tx3">
                    {m.settings_providers_host_mode_hint()}
                  </span>
                </span>
                <Switch
                  checked={form.useHostHome}
                  aria-label={m.settings_providers_host_mode_label()}
                  onCheckedChange={(checked) => setForm({ ...form, useHostHome: checked })}
                />
              </label>
              {!form.useHostHome && (
                <Field
                  label={m.settings_providers_isolated_label()}
                  htmlFor="provider-detail-isolated"
                  hint={m.settings_providers_isolated_hint()}
                >
                  <TextInput
                    id="provider-detail-isolated"
                    value={form.isolatedConfigDir}
                    onChange={(event) =>
                      setForm({ ...form, isolatedConfigDir: event.target.value })
                    }
                    placeholder={m.settings_providers_isolated_placeholder()}
                    className="h-7 font-mono text-[12px]"
                  />
                </Field>
              )}
              <Field
                label={homeDirLabel(providerId)}
                htmlFor="provider-detail-home"
                hint={m.settings_providers_home_hint()}
              >
                <TextInput
                  id="provider-detail-home"
                  value={form.providerHomeDir}
                  onChange={(event) => setForm({ ...form, providerHomeDir: event.target.value })}
                  placeholder={homeDirPlaceholder(providerId)}
                  className="h-7 font-mono text-[12px]"
                />
              </Field>
              <Field
                label={m.settings_providers_launch_args_label()}
                htmlFor="provider-detail-launch-args"
                hint={m.settings_providers_launch_args_hint()}
              >
                <TextInput
                  id="provider-detail-launch-args"
                  value={form.launchArgs}
                  onChange={(event) => setForm({ ...form, launchArgs: event.target.value })}
                  placeholder={m.settings_providers_launch_args_placeholder()}
                  className="h-7 font-mono text-[12px]"
                />
              </Field>
              <div className="bg-s2">
                <button
                  type="button"
                  aria-expanded={envOpen}
                  onClick={() => setEnvOpen((current) => !current)}
                  className="flex w-full items-center justify-between gap-2 px-2.5 py-2 text-left text-[12px] leading-4 text-tx2 transition-colors hover:text-foreground"
                >
                  <span>{m.settings_providers_advanced_env()}</span>
                  <span className="flex items-center gap-1.5">
                    {form.envRows.length > 0 ? (
                      <span className="inline-flex h-4 min-w-4 items-center justify-center bg-s4 px-1 text-[10px] leading-none font-medium tabular-nums">
                        {form.envRows.length}
                      </span>
                    ) : null}
                    <ChevronDown
                      className={cn("size-3.5 transition-transform", envOpen && "rotate-180")}
                    />
                  </span>
                </button>
                {envOpen ? (
                  <div className="border-t border-background px-2.5 py-2">
                    <EnvEditor
                      rows={form.envRows}
                      onChange={(envRows) => setForm({ ...form, envRows })}
                    />
                  </div>
                ) : null}
              </div>
            </div>
          </SettingsCard>

          <SettingsCard>
            <SettingsToggleRow
              className="border-t-0"
              title={m.settings_providers_usage_section()}
              description={m.settings_providers_usage_description()}
            >
              <Switch
                checked={form.usageAccessEnabled}
                aria-label={m.settings_providers_usage_aria({ name: profile.name })}
                onCheckedChange={(checked) => setForm({ ...form, usageAccessEnabled: checked })}
              />
            </SettingsToggleRow>
          </SettingsCard>

          {profile.profileId.length > 0 ? (
            <ProviderIntegrationCard profileId={profile.profileId} />
          ) : null}

          <div className="flex items-center gap-4 px-1 pt-1">
            <div className="min-w-0 flex-1">
              <p className="text-[13px] leading-5 font-medium text-foreground">
                {m.settings_providers_delete()}
              </p>
              <p className="text-[12px] leading-4 text-tx3">{m.settings_providers_delete_hint()}</p>
            </div>
            <Button
              type="button"
              size="sm"
              variant="destructive"
              onClick={() => setDeleteOpen(true)}
            >
              <Trash2 className="size-3.5" />
              {m.settings_providers_delete()}
            </Button>
          </div>
        </div>
      </div>

      <div className="flex items-center gap-2.5 border-t border-background bg-side px-4 py-3 sm:px-7">
        <span className="flex flex-1 items-center gap-2">
          {dirty ? (
            <StatusPill tone="warn">{m.settings_providers_unsaved()}</StatusPill>
          ) : (
            <span className="text-[12px] leading-4 text-tx3">
              {updateProfile.isSuccess
                ? m.settings_providers_saved()
                : m.settings_providers_no_changes()}
            </span>
          )}
        </span>
        <Button type="button" size="sm" disabled={!dirty} onClick={reset}>
          {m.settings_providers_reset()}
        </Button>
        <Button
          type="button"
          size="sm"
          variant="primary"
          disabled={!dirty || nameInvalid || badgeTooLong || updateProfile.isPending}
          onClick={save}
        >
          {updateProfile.isPending ? <Loader2 className="size-3.5 animate-spin" /> : null}
          {updateProfile.isPending ? m.settings_providers_saving() : m.settings_providers_save()}
        </Button>
      </div>
      {updateProfile.isError ? (
        <p className="border-t border-background bg-side px-4 py-2 text-[11px] text-err sm:px-7">
          {describeConnectError(updateProfile.error)}
        </p>
      ) : null}

      <Dialog open={deleteOpen} onOpenChange={setDeleteOpen}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>{m.settings_providers_delete_title()}</DialogTitle>
            <DialogDescription>
              {m.settings_providers_delete_description({ name: profile.name })}
            </DialogDescription>
          </DialogHeader>
          <label className="flex items-start gap-2 px-6 text-xs leading-5 text-foreground">
            <input
              type="checkbox"
              className="mt-0.5 size-3.5 [accent-color:var(--ac)]"
              checked={wipeConfigDir}
              onChange={(event) => setWipeConfigDir(event.target.checked)}
            />
            <span>
              {m.settings_providers_delete_wipe()}
              <span className="mt-0.5 block text-[11px] text-tx3">
                {m.settings_providers_delete_wipe_hint()}
              </span>
            </span>
          </label>
          {deleteProfile.isError ? (
            <p className="px-6 text-[11px] text-err">{describeConnectError(deleteProfile.error)}</p>
          ) : null}
          <DialogFooter>
            <Button
              type="button"
              variant="ghost"
              onClick={() => setDeleteOpen(false)}
              disabled={deleteProfile.isPending}
            >
              {m.common_cancel()}
            </Button>
            <Button
              type="button"
              variant="destructive"
              disabled={deleteProfile.isPending}
              onClick={() => {
                deleteProfile.mutate(
                  create(DeleteAccountProfileRequestSchema, {
                    profileId: profile.profileId,
                    wipeConfigDir,
                  }),
                  {
                    onSuccess: () => {
                      setDeleteOpen(false);
                      invalidateAcrossWindows("accounts");
                      onDeleted(profile.profileId);
                    },
                  },
                );
              }}
            >
              {deleteProfile.isPending
                ? m.settings_providers_deleting()
                : m.settings_providers_delete_confirm()}
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}
