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
import { m } from "../../../paraglide/messages.js";
import { invalidateAcrossWindows } from "../../../platform/use-window-lifecycle";
import { getWindowBus } from "../../../platform/window-bus";
import {
  homeDirLabel,
  homeDirPlaceholder,
  profileProviderId,
  profileVersion,
  providerStatusView,
  type ProviderStatusView,
} from "./provider-display";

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
    <div className="flex flex-wrap items-start gap-2 rounded-lg border border-border bg-muted/30 px-3 py-2.5">
      <div className="min-w-0 flex-1">
        {status.kind === "authenticated" ? (
          <p className="text-xs text-foreground">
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
          </p>
        ) : null}
        {status.kind === "unauthenticated" && status.checked === false ? (
          <p className="text-xs text-muted-foreground">{m.settings_providers_never_checked()}</p>
        ) : null}
        {status.kind === "unauthenticated" && status.checked !== false ? (
          <p className="text-xs text-muted-foreground">
            {m.settings_providers_status_unauthenticated()} ·{" "}
            {m.settings_providers_status_unauthenticated_hint()}
          </p>
        ) : null}
        {status.kind === "disabled" ? (
          <p className="text-xs text-muted-foreground">
            {m.settings_providers_status_disabled_hint()}
          </p>
        ) : null}
        {status.kind === "error" ? (
          <p className="text-xs text-destructive">
            {errorMessage !== undefined && errorMessage.length > 0
              ? m.settings_providers_status_error_hint({ message: errorMessage })
              : m.settings_providers_status_error_generic()}
          </p>
        ) : null}
      </div>
      <Button type="button" size="sm" variant="outline" disabled={checking} onClick={onCheck}>
        {checking ? <Loader2 className="size-4 animate-spin" /> : <RotateCcw className="size-4" />}
        {m.settings_providers_check_now()}
      </Button>
    </div>
  );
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
    <div className="flex flex-wrap items-center gap-2">
      <span className="text-xs text-muted-foreground">{m.settings_providers_acp_title()}</span>
      <Badge variant={badge.variant}>{badge.label}</Badge>
      {showInstall ? (
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={installAdapter.isPending || running}
          onClick={() => {
            installAdapter.mutate(request, {
              onSuccess: () => invalidateAcrossWindows("cluster"),
            });
          }}
        >
          {running || installAdapter.isPending ? <Loader2 className="size-4 animate-spin" /> : null}
          {running || installAdapter.isPending
            ? m.settings_providers_acp_installing()
            : m.settings_providers_acp_install()}
        </Button>
      ) : null}
      {job !== undefined ? (
        <span
          className={cn(
            "text-[11px]",
            job.state === AdapterInstallState.FAILED ? "text-destructive" : "text-muted-foreground",
          )}
        >
          {adapterInstallStateLabel(job.state)}
          {job.message.length > 0 ? ` · ${job.message}` : ""}
        </span>
      ) : null}
      {!acpAvailable && installHint.length > 0 ? (
        <span className="basis-full text-[11px] leading-relaxed text-warning">
          {m.settings_providers_acp_install_hint()}
        </span>
      ) : null}
      {installAdapter.isError ? (
        <span className="basis-full text-[11px] text-destructive">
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
    <div className="flex flex-col gap-1">
      <Button
        type="button"
        size="sm"
        variant="outline"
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
          <Loader2 className="size-4 animate-spin" />
        ) : (
          <Terminal className="size-4" />
        )}
        {createSession.isPending
          ? m.settings_providers_sign_in_terminal_pending()
          : m.settings_providers_sign_in_terminal()}
      </Button>
      <p className="text-[10px] text-muted-foreground">
        {m.settings_providers_sign_in_terminal_hint()}
      </p>
      {error !== undefined ? <p className="text-[11px] text-destructive">{error}</p> : null}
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
    <div className="space-y-1.5">
      {rows.length === 0 ? (
        <p className="text-[11px] text-muted-foreground">{m.settings_providers_env_empty()}</p>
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
            <Trash2 className="size-4" />
          </Button>
        </div>
      ))}
      <Button
        type="button"
        size="sm"
        variant="ghost"
        onClick={() => onChange([...rows, { id: nextEnvRowId(), key: "", value: "" }])}
      >
        <Plus className="size-4" />
        {m.settings_providers_env_add()}
      </Button>
      <p className="text-[10px] text-muted-foreground">
        {m.settings_providers_env_sensitive_hint()}
      </p>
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

  const reset = () => {
    setForm(baseline);
  };

  const save = () => {
    if (!dirty || nameInvalid || badgeTooLong || updateProfile.isPending) {
      return;
    }
    updateProfile.mutate(
      create(UpdateAccountProfileRequestSchema, {
        profileId: profile.profileId,
        name: form.name.trim(),
        shortBadge: form.shortBadge.trim(),
        usageAccessEnabled: form.usageAccessEnabled,
        executablePath: form.executablePath.trim(),
        providerHomeDir: form.providerHomeDir.trim(),
        isolatedConfigDir: form.isolatedConfigDir.trim(),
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
      <div className="flex items-center gap-2.5 border-b border-border px-4 py-3">
        <span className="flex size-8 shrink-0 items-center justify-center rounded-md border border-border bg-muted text-muted-foreground">
          <AgentLogo providerId={providerId} provider={profile.provider} className="size-4" />
        </span>
        <div className="min-w-0 flex-1">
          <p className="truncate text-sm font-medium text-foreground">{profile.name}</p>
          <p className="truncate font-mono text-[10px] text-muted-foreground">
            {providerId}
            {version !== undefined ? ` · ${version}` : ""}
          </p>
        </div>
        {profile.status?.updateAvailable === true ? (
          <Badge variant="warning">
            <ArrowUp className="size-2.5" aria-hidden="true" />
            {m.settings_providers_update_available()}
          </Badge>
        ) : null}
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          aria-label={m.settings_providers_check_now()}
          title={m.settings_providers_check_now()}
          disabled={checkStatus.isPending}
          onClick={() => {
            checkStatus.mutate({ profileId: profile.profileId, force: true });
          }}
        >
          {checkStatus.isPending ? (
            <Loader2 className="size-4 animate-spin" />
          ) : (
            <RotateCcw className="size-4" />
          )}
        </Button>
        <Button
          type="button"
          size="icon-sm"
          variant="ghost"
          aria-label={m.settings_providers_delete()}
          title={m.settings_providers_delete()}
          onClick={() => setDeleteOpen(true)}
        >
          <Trash2 className="size-4" />
        </Button>
      </div>

      <div className="min-h-0 flex-1 overflow-y-auto">
        <div className="space-y-5 px-4 py-4">
          <section className="space-y-2.5">
            <h3 className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
              {m.settings_providers_status_section()}
            </h3>
            <StatusBanner
              profile={profile}
              status={status}
              checking={checkStatus.isPending}
              onCheck={() => checkStatus.mutate({ profileId: profile.profileId, force: true })}
            />
            <AcpAdapterRow
              providerId={providerId}
              acpAvailable={capability?.acpAvailable ?? false}
              resolutionSource={capability?.resolutionSource ?? ResolutionSource.UNSPECIFIED}
              installHint={capability?.installHint ?? ""}
            />
            <TerminalLoginButton profile={profile} />
            {capabilities.isError ? (
              <p className="text-[11px] text-destructive">
                {describeConnectError(capabilities.error)}
              </p>
            ) : null}
            {checkStatus.isError ? (
              <p className="text-[11px] text-destructive">
                {describeConnectError(checkStatus.error)}
              </p>
            ) : null}
          </section>

          <section className="space-y-2.5">
            <h3 className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
              {m.settings_providers_display_name_section()}
            </h3>
            <div className="grid gap-2.5 sm:grid-cols-[minmax(0,1fr)_5rem]">
              <Field
                label={m.settings_providers_name_label()}
                htmlFor="provider-detail-name"
                error={nameInvalid ? m.settings_providers_name_required() : undefined}
              >
                <TextInput
                  id="provider-detail-name"
                  value={form.name}
                  onChange={(event) => setForm({ ...form, name: event.target.value })}
                  className="h-8 text-xs"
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
                  className="h-8 text-xs"
                />
              </Field>
            </div>
          </section>

          <section className="flex items-start justify-between gap-4">
            <div className="min-w-0">
              <h3 className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
                {m.settings_providers_usage_section()}
              </h3>
              <p className="mt-1 text-xs text-muted-foreground">
                {m.settings_providers_usage_description()}
              </p>
            </div>
            <Switch
              checked={form.usageAccessEnabled}
              aria-label={m.settings_providers_usage_aria({ name: profile.name })}
              onCheckedChange={(checked) => setForm({ ...form, usageAccessEnabled: checked })}
            />
          </section>

          <section className="space-y-2.5">
            <div>
              <h3 className="text-[11px] font-medium tracking-wide text-muted-foreground uppercase">
                {m.settings_providers_runtime_section()}
              </h3>
              <p className="mt-1 text-xs text-muted-foreground">
                {m.settings_providers_runtime_description()}
              </p>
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
                className="h-8 font-mono text-xs"
              />
            </Field>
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
                className="h-8 font-mono text-xs"
              />
            </Field>
            <Field
              label={m.settings_providers_isolated_label()}
              htmlFor="provider-detail-isolated"
              hint={m.settings_providers_isolated_hint()}
            >
              <TextInput
                id="provider-detail-isolated"
                value={form.isolatedConfigDir}
                onChange={(event) => setForm({ ...form, isolatedConfigDir: event.target.value })}
                placeholder={m.settings_providers_isolated_placeholder()}
                className="h-8 font-mono text-xs"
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
                className="h-8 font-mono text-xs"
              />
            </Field>
            <div className="rounded-md border border-border">
              <button
                type="button"
                aria-expanded={envOpen}
                onClick={() => setEnvOpen((current) => !current)}
                className="flex w-full items-center justify-between gap-2 px-2.5 py-2 text-left text-xs text-muted-foreground transition-colors hover:text-foreground"
              >
                <span>{m.settings_providers_advanced_env()}</span>
                <span className="flex items-center gap-1.5">
                  {form.envRows.length > 0 ? (
                    <Badge variant="muted">{form.envRows.length}</Badge>
                  ) : null}
                  <ChevronDown
                    className={cn("size-3.5 transition-transform", envOpen && "rotate-180")}
                  />
                </span>
              </button>
              {envOpen ? (
                <div className="border-t border-border px-2.5 py-2">
                  <EnvEditor
                    rows={form.envRows}
                    onChange={(envRows) => setForm({ ...form, envRows })}
                  />
                </div>
              ) : null}
            </div>
          </section>
        </div>
      </div>

      {dirty || updateProfile.isSuccess ? (
        <div className="flex items-center gap-2 border-t border-border bg-card/40 px-4 py-2.5">
          <span className="flex-1 text-[11px] text-muted-foreground">
            {dirty
              ? m.settings_providers_unsaved()
              : updateProfile.isSuccess
                ? m.settings_providers_saved()
                : ""}
          </span>
          <Button type="button" size="sm" variant="ghost" disabled={!dirty} onClick={reset}>
            {m.settings_providers_reset()}
          </Button>
          <Button
            type="button"
            size="sm"
            disabled={!dirty || nameInvalid || badgeTooLong || updateProfile.isPending}
            onClick={save}
          >
            {updateProfile.isPending ? <Loader2 className="size-4 animate-spin" /> : null}
            {updateProfile.isPending ? m.settings_providers_saving() : m.settings_providers_save()}
          </Button>
        </div>
      ) : null}
      {updateProfile.isError ? (
        <p className="border-t border-border px-4 py-2 text-[11px] text-destructive">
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
          <label className="flex items-start gap-2 text-xs text-foreground">
            <input
              type="checkbox"
              className="mt-0.5"
              checked={wipeConfigDir}
              onChange={(event) => setWipeConfigDir(event.target.checked)}
            />
            <span>
              {m.settings_providers_delete_wipe()}
              <span className="mt-0.5 block text-[11px] text-muted-foreground">
                {m.settings_providers_delete_wipe_hint()}
              </span>
            </span>
          </label>
          {deleteProfile.isError ? (
            <p className="text-[11px] text-destructive">
              {describeConnectError(deleteProfile.error)}
            </p>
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
