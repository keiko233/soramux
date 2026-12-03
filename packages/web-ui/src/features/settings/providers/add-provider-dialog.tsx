// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AdapterInstallState,
  AgentProvider,
  AgentTransport,
  CreateAccountProfileRequestSchema,
  RemoveCustomAgentRequestSchema,
  UpsertCustomAgentRequestSchema,
  type AcpRegistryEntry,
} from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import Alert from "~icons/solar/danger-circle-linear";
import Loader2 from "~icons/solar/refresh-circle-linear";
import Plus from "~icons/solar/add-linear";
import RefreshCw from "~icons/solar/refresh-linear";
import Search from "~icons/solar/magnifer-linear";
import Trash2 from "~icons/solar/trash-bin-trash-linear";
import {
  adapterInstallRequest,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  useAdapterInstallJob,
} from "../../../api/adapter-installs";
import { useCreateAccountProfile } from "../../../api/accounts";
import {
  useAgentCapabilities,
  useInstallAgentAdapter,
  useListAcpRegistry,
  useReloadAgentConfig,
  useRemoveCustomAgent,
  useSyncAcpRegistry,
  useUpsertCustomAgent,
} from "../../../api/cluster";
import { describeConnectError } from "../../../api/errors";
import { AgentLogo } from "../../../components/agent-logo";
import { Badge } from "../../../components/ui/badge";
import { Button } from "../../../components/ui/button";
import { cn } from "../../../components/ui/cn";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Field, TextInput } from "../../../components/ui/form";
import { Switch } from "../../../components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../../components/ui/tabs";
import { m } from "../../../paraglide/messages.js";
import { invalidateAcrossWindows } from "../../../platform/use-window-lifecycle";
import { builtinProviderId, homeDirLabel, homeDirPlaceholder } from "./provider-display";

/** Mirrors `ProviderId::parse` so the daemon never sees an invalid slug. */
const SLUG_PATTERN = /^[a-z0-9][a-z0-9._-]{0,63}$/u;

export type AddProviderTab = "builtin" | "registry" | "custom";

const BUILTIN_PROVIDERS = [
  AgentProvider.CLAUDE_CODE,
  AgentProvider.CODEX,
  AgentProvider.ANTIGRAVITY,
  AgentProvider.OPENCODE,
  AgentProvider.CURSOR,
] as const;

function defaultName(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "Claude Code";
    case AgentProvider.CODEX:
      return "Codex";
    case AgentProvider.ANTIGRAVITY:
      return "Antigravity";
    case AgentProvider.OPENCODE:
      return "OpenCode";
    case AgentProvider.CURSOR:
      return "Cursor";
    default:
      return "";
  }
}

function BuiltinInstanceForm({
  onCreated,
  onCancel,
  initialProvider,
}: {
  readonly onCreated: (profileId: string) => void;
  readonly onCancel: () => void;
  readonly initialProvider?: AgentProvider;
}) {
  const createProfile = useCreateAccountProfile();
  const catalog = useAgentCapabilities();
  const [provider, setProvider] = useState<AgentProvider>(
    initialProvider !== undefined && initialProvider !== AgentProvider.CUSTOM
      ? initialProvider
      : AgentProvider.CLAUDE_CODE,
  );
  const [name, setName] = useState(() => defaultName(provider));
  const [shortBadge, setShortBadge] = useState("");
  const [providerHomeDir, setProviderHomeDir] = useState("");
  const [isolatedConfigDir, setIsolatedConfigDir] = useState("");
  const [useHostHome, setUseHostHome] = useState(false);
  const [executablePath, setExecutablePath] = useState("");

  const trimmedName = name.trim();
  const badgeTooLong = shortBadge.trim().length > 4;
  const nameInvalid = trimmedName.length === 0 || trimmedName.length > 80;
  const busy = createProfile.isPending;

  const submit = () => {
    if (nameInvalid || badgeTooLong || busy) {
      return;
    }
    const hostHome = useHostHome
      ? providerHomeDir.trim() || homeDirPlaceholder(builtinProviderId(provider))
      : undefined;
    createProfile.mutate(
      create(CreateAccountProfileRequestSchema, {
        name: trimmedName,
        provider,
        providerId: builtinProviderId(provider),
        shortBadge: shortBadge.trim(),
        providerHomeDir: hostHome ?? providerHomeDir.trim(),
        isolatedConfigDir: hostHome ?? isolatedConfigDir.trim(),
        executablePath: executablePath.trim(),
        launchArgs: [],
        extraEnv: {},
      }),
      {
        onSuccess: (profile) => {
          invalidateAcrossWindows("accounts");
          onCreated(profile.profileId);
        },
      },
    );
  };

  return (
    <form
      className="flex flex-col"
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <div className="flex flex-col gap-4 px-6 py-5">
        <div className="flex flex-col gap-2">
          <span className="text-[12px] leading-4 font-medium text-tx2">
            {m.settings_providers_provider_label()}
          </span>
          <div className="grid grid-cols-2 gap-2 sm:grid-cols-3">
            {BUILTIN_PROVIDERS.map((option) => {
              const active = option === provider;
              const detected = catalog.data?.agents.find(
                (agent) => agent.providerId === builtinProviderId(option),
              );
              const unavailable =
                detected === undefined || (!detected.cliInstalled && !detected.acpAvailable);
              return (
                <button
                  key={option}
                  type="button"
                  aria-pressed={active}
                  onClick={() => {
                    setProvider(option);
                    if (
                      name.trim().length === 0 ||
                      BUILTIN_PROVIDERS.some((candidate) => defaultName(candidate) === name.trim())
                    ) {
                      setName(defaultName(option));
                    }
                  }}
                  className={cn(
                    "flex items-center gap-2.5 p-3 text-left transition-colors",
                    active ? "bg-ac-soft" : "bg-s2 hover:bg-s3",
                  )}
                >
                  <span className="flex size-7 shrink-0 items-center justify-center bg-s3">
                    <AgentLogo provider={option} className="size-[18px]" />
                  </span>
                  <span className="flex min-w-0 flex-1 flex-col">
                    <span className="truncate text-[13px] leading-5 font-medium text-foreground">
                      {defaultName(option)}
                    </span>
                    <span
                      className={cn(
                        "truncate text-[11px] leading-4",
                        unavailable ? "text-warn" : "text-tx3",
                      )}
                    >
                      {unavailable
                        ? m.common_not_installed()
                        : detected.defaultTransport === AgentTransport.TERMINAL
                          ? m.settings_agent_transport_terminal()
                          : detected.version.length > 0
                            ? m.settings_providers_detected({ version: detected.version })
                            : m.settings_providers_detected_no_version()}
                    </span>
                  </span>
                </button>
              );
            })}
          </div>
        </div>

        <div className="grid gap-3 sm:grid-cols-[2fr_1fr]">
          <Field
            label={m.settings_providers_name_label()}
            htmlFor="add-provider-builtin-name"
            error={trimmedName.length === 0 ? m.settings_providers_name_required() : undefined}
          >
            <TextInput
              id="add-provider-builtin-name"
              value={name}
              onChange={(event) => setName(event.target.value)}
              placeholder={m.settings_accounts_profile_name_placeholder()}
              className="h-7 text-[13px]"
            />
          </Field>
          <Field
            label={m.settings_providers_badge_label()}
            htmlFor="add-provider-builtin-badge"
            error={badgeTooLong ? m.settings_providers_badge_too_long() : undefined}
          >
            <TextInput
              id="add-provider-builtin-badge"
              value={shortBadge}
              maxLength={4}
              onChange={(event) => setShortBadge(event.target.value)}
              className="h-7 text-[13px]"
            />
          </Field>
        </div>

        <div className="flex flex-col gap-3 bg-s1 p-3">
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
              checked={useHostHome}
              aria-label={m.settings_providers_host_mode_label()}
              onCheckedChange={setUseHostHome}
            />
          </label>
          {!useHostHome && (
            <Field
              label={m.settings_providers_isolated_label()}
              htmlFor="add-provider-builtin-isolated"
              hint={m.settings_providers_isolated_hint()}
            >
              <TextInput
                id="add-provider-builtin-isolated"
                value={isolatedConfigDir}
                onChange={(event) => setIsolatedConfigDir(event.target.value)}
                placeholder={m.settings_providers_isolated_placeholder()}
                className="h-7 font-mono text-[12px]"
              />
            </Field>
          )}
          <Field
            label={homeDirLabel(builtinProviderId(provider))}
            htmlFor="add-provider-builtin-home"
            hint={m.settings_providers_home_hint()}
          >
            <TextInput
              id="add-provider-builtin-home"
              value={providerHomeDir}
              onChange={(event) => setProviderHomeDir(event.target.value)}
              placeholder={homeDirPlaceholder(builtinProviderId(provider))}
              className="h-7 font-mono text-[12px]"
            />
          </Field>
          <Field
            label={m.settings_providers_executable_label()}
            htmlFor="add-provider-builtin-executable"
            hint={m.settings_providers_executable_hint()}
          >
            <TextInput
              id="add-provider-builtin-executable"
              value={executablePath}
              onChange={(event) => setExecutablePath(event.target.value)}
              placeholder={m.settings_providers_executable_placeholder()}
              className="h-7 font-mono text-[12px]"
            />
          </Field>
        </div>

        <p className="text-[12px] leading-4 text-tx3">{m.settings_providers_builtin_hint()}</p>
        {createProfile.error ? (
          <p role="alert" className="text-xs text-err">
            {describeConnectError(createProfile.error)}
          </p>
        ) : null}
      </div>

      <div className="flex items-center justify-end gap-2 bg-s2 px-6 py-4">
        <Button type="button" onClick={onCancel}>
          {m.common_cancel()}
        </Button>
        <Button type="submit" variant="primary" disabled={nameInvalid || badgeTooLong || busy}>
          {busy ? <Loader2 className="size-3.5 animate-spin" /> : <Plus className="size-3.5" />}
          {busy ? m.settings_providers_creating() : m.settings_providers_create()}
        </Button>
      </div>
    </form>
  );
}

function RegistryAdapterRow({ entry }: { readonly entry: AcpRegistryEntry }) {
  const installAdapter = useInstallAgentAdapter();
  const providerId = `registry:${entry.id}`;
  const job = useAdapterInstallJob(providerId);
  const running = job !== undefined && !isTerminalAdapterInstallState(job.state);
  const request = adapterInstallRequest(providerId);

  return (
    <div className="flex min-h-14 items-center gap-3 px-2 py-2">
      <span className="flex size-7 shrink-0 items-center justify-center bg-s3">
        <AgentLogo providerId={entry.id} className="size-[18px]" />
      </span>
      <div className="min-w-0 flex-1">
        <p className="truncate text-[13px] leading-5 font-medium text-foreground">
          {entry.name || entry.id}
        </p>
        <p className="truncate text-[12px] leading-4 text-tx3">
          {entry.description || `registry:${entry.id}`}
        </p>
        {job !== undefined ? (
          <p
            className={cn(
              "mt-0.5 text-[10px]",
              job.state === AdapterInstallState.FAILED ? "text-err" : "text-tx3",
            )}
          >
            {adapterInstallStateLabel(job.state)}
            {job.message.length > 0 ? ` · ${job.message}` : ""}
          </p>
        ) : null}
      </div>
      <span className="font-mono text-[11px] text-tx3">{entry.version}</span>
      {entry.installed ? (
        <>
          <Badge variant="muted">{m.common_installed()}</Badge>
          <Button type="button" size="sm" disabled>
            {m.common_installed()}
          </Button>
        </>
      ) : (
        <Button
          type="button"
          size="sm"
          disabled={installAdapter.isPending || running || request === undefined}
          onClick={() => {
            if (request === undefined) {
              return;
            }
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
            : m.settings_providers_install()}
        </Button>
      )}
    </div>
  );
}

function RegistryPanel({ onCancel }: { readonly onCancel: () => void }) {
  const [query, setQuery] = useState("");
  const registry = useListAcpRegistry(query.trim());
  const sync = useSyncAcpRegistry();
  const entries = registry.data?.entries ?? [];

  return (
    <div className="flex min-h-0 flex-col">
      <div className="flex items-center gap-2 px-6 pt-4 pb-2">
        <label className="flex h-8 flex-1 items-center gap-2 bg-s1 px-2.5">
          <Search className="size-3.5 shrink-0 text-tx3" aria-hidden="true" />
          <input
            value={query}
            onChange={(event) => setQuery(event.target.value)}
            placeholder={m.settings_agent_filter_registry()}
            aria-label={m.project_picker_filter_registry()}
            className="min-w-0 flex-1 border-0 bg-transparent text-[13px] leading-5 text-foreground outline-none placeholder:text-tx3"
          />
        </label>
        <Button
          type="button"
          size="sm"
          disabled={sync.isPending}
          onClick={() => {
            sync.mutate({}, { onSuccess: () => invalidateAcrossWindows("cluster") });
          }}
        >
          {sync.isPending ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <RefreshCw className="size-3.5" />
          )}
          {m.common_sync()}
        </Button>
      </div>
      <p className="px-6 pb-2 text-[12px] leading-4 text-tx3">
        {m.settings_providers_registry_description()}
      </p>
      {sync.isError ? (
        <p className="px-6 text-[11px] text-err">{describeConnectError(sync.error)}</p>
      ) : null}
      {registry.isError ? (
        <p className="px-6 text-[11px] text-err">{describeConnectError(registry.error)}</p>
      ) : null}
      {entries.length === 0 && !registry.isPending ? (
        <p className="px-6 py-4 text-[11px] text-tx3">{m.settings_agent_no_cached_registry()}</p>
      ) : null}
      <div className="max-h-[min(26rem,48vh)] overflow-y-auto px-4 pb-2">
        {entries.map((entry) => (
          <RegistryAdapterRow key={entry.id} entry={entry} />
        ))}
      </div>
      <div className="flex justify-end bg-s2 px-6 py-4">
        <Button type="button" onClick={onCancel}>
          {m.common_cancel()}
        </Button>
      </div>
    </div>
  );
}

function CustomAgentPanel({ onCancel }: { readonly onCancel: () => void }) {
  const upsert = useUpsertCustomAgent();
  const removeCustom = useRemoveCustomAgent();
  const capabilities = useAgentCapabilities();
  const reload = useReloadAgentConfig();
  const [slug, setSlug] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [command, setCommand] = useState("");
  const [transport, setTransport] = useState<AgentTransport>(AgentTransport.ACP);
  const [error, setError] = useState<string | undefined>(undefined);
  const slugValid = SLUG_PATTERN.test(slug);
  const customAgents = useMemo(
    () =>
      (capabilities.data?.agents ?? []).filter((agent) => agent.providerId.startsWith("custom:")),
    [capabilities.data?.agents],
  );

  return (
    <div className="flex min-h-0 flex-col">
      <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto px-6 py-5">
        <p className="text-[12px] leading-4 text-tx3">
          {m.settings_providers_custom_description()}
        </p>
        <Field label={m.settings_agent_display_name()} htmlFor="add-provider-custom-name">
          <TextInput
            id="add-provider-custom-name"
            value={displayName}
            onChange={(event) => setDisplayName(event.target.value)}
            placeholder={m.settings_agent_display_name_placeholder()}
            className="h-7 text-[13px]"
          />
        </Field>
        <Field
          label={m.settings_agent_slug()}
          htmlFor="add-provider-custom-slug"
          error={slug.length > 0 && !slugValid ? m.settings_agent_slug_invalid() : undefined}
          hint={m.settings_agent_slug_hint()}
        >
          <TextInput
            id="add-provider-custom-slug"
            value={slug}
            onChange={(event) => setSlug(event.target.value)}
            placeholder={m.settings_agent_slug_placeholder()}
            className="h-7 font-mono text-[12px]"
          />
        </Field>
        <Field
          label={m.settings_agent_command()}
          htmlFor="add-provider-custom-command"
          hint={m.settings_agent_command_hint()}
        >
          <TextInput
            id="add-provider-custom-command"
            value={command}
            onChange={(event) => setCommand(event.target.value)}
            placeholder={m.settings_agent_command_placeholder()}
            className="h-7 font-mono text-[12px]"
          />
        </Field>
        <div className="flex flex-col gap-2">
          <span className="text-[12px] leading-4 font-medium text-tx2">
            {m.settings_agent_transport_auto()}
          </span>
          <div className="flex self-start bg-s2">
            <button
              type="button"
              aria-pressed={transport === AgentTransport.ACP}
              onClick={() => setTransport(AgentTransport.ACP)}
              className={cn(
                "h-6 px-3 text-[12px] leading-none font-medium",
                transport === AgentTransport.ACP
                  ? "bg-ac text-ac-ink"
                  : "text-tx2 hover:bg-s3 hover:text-foreground",
              )}
            >
              ACP
            </button>
            <button
              type="button"
              aria-pressed={transport === AgentTransport.TERMINAL}
              onClick={() => setTransport(AgentTransport.TERMINAL)}
              className={cn(
                "h-6 px-3 text-[12px] leading-none font-medium",
                transport === AgentTransport.TERMINAL
                  ? "bg-ac text-ac-ink"
                  : "text-tx2 hover:bg-s3 hover:text-foreground",
              )}
            >
              {m.settings_agent_transport_terminal()}
            </button>
          </div>
        </div>
        {error !== undefined ? (
          <div className="flex items-center gap-2.5 bg-s2 px-3 py-2 text-[13px] leading-5 text-foreground">
            <Alert className="size-4 shrink-0 text-err" aria-hidden="true" />
            <span>{error}</span>
          </div>
        ) : null}

        <div className="mt-1 flex items-center justify-between gap-2 border-t border-background pt-3">
          <span className="text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase">
            {m.settings_providers_custom_title()}
          </span>
          <Button
            type="button"
            size="sm"
            variant="ghost"
            disabled={reload.isPending}
            onClick={() =>
              reload.mutate({}, { onSuccess: () => invalidateAcrossWindows("cluster") })
            }
          >
            {reload.isPending ? (
              <Loader2 className="size-3.5 animate-spin" />
            ) : (
              <RefreshCw className="size-3.5" />
            )}
            {m.settings_agent_reload_config()}
          </Button>
        </div>
        {customAgents.length === 0 ? (
          <p className="text-[11px] text-tx3">{m.settings_agent_empty_description()}</p>
        ) : (
          <div className="flex flex-col divide-y divide-background">
            {customAgents.map((agent) => (
              <div key={agent.providerId} className="flex items-center gap-2 py-2">
                <AgentLogo
                  providerId={agent.providerId}
                  provider={agent.provider}
                  className="size-4"
                />
                <span className="min-w-0 flex-1 truncate text-[13px] text-foreground">
                  {agent.displayName || agent.providerId}
                </span>
                <Badge variant="muted">
                  {agent.defaultTransport === AgentTransport.TERMINAL
                    ? m.settings_agent_transport_terminal()
                    : m.composer_transport_acp()}
                </Badge>
                <Button
                  type="button"
                  size="icon-sm"
                  variant="ghost"
                  aria-label={m.settings_agent_remove()}
                  disabled={removeCustom.isPending}
                  onClick={() => {
                    removeCustom.mutate(
                      create(RemoveCustomAgentRequestSchema, {
                        slug: agent.providerId.slice("custom:".length),
                      }),
                      { onSuccess: () => invalidateAcrossWindows("cluster") },
                    );
                  }}
                >
                  <Trash2 className="size-3.5" />
                </Button>
              </div>
            ))}
          </div>
        )}
        {removeCustom.isError ? (
          <p className="text-[11px] text-err">{describeConnectError(removeCustom.error)}</p>
        ) : null}
      </div>

      <div className="flex items-center justify-end gap-2 bg-s2 px-6 py-4">
        <Button type="button" onClick={onCancel}>
          {m.common_cancel()}
        </Button>
        <Button
          type="button"
          variant="primary"
          disabled={upsert.isPending || !slugValid}
          onClick={() => {
            setError(undefined);
            const argv = command.trim().length > 0 ? command.trim().split(/\s+/u) : [];
            if (transport === AgentTransport.ACP && argv.length === 0) {
              setError(m.settings_agent_validation_command_required());
              return;
            }
            upsert.mutate(
              create(UpsertCustomAgentRequestSchema, {
                slug,
                displayName,
                transport,
                command: argv,
              }),
              {
                onSuccess: () => {
                  setSlug("");
                  setDisplayName("");
                  setCommand("");
                  invalidateAcrossWindows("cluster");
                },
                onError: (submitError) => setError(describeConnectError(submitError)),
              },
            );
          }}
        >
          {upsert.isPending ? (
            <Loader2 className="size-3.5 animate-spin" />
          ) : (
            <Plus className="size-3.5" />
          )}
          {m.settings_providers_create()}
        </Button>
      </div>
    </div>
  );
}

export interface AddProviderDialogProps {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly initialTab?: AddProviderTab;
  readonly initialProvider?: AgentProvider;
  readonly onCreated?: (profileId: string) => void;
}

export function AddProviderDialog({
  open,
  onOpenChange,
  initialTab = "builtin",
  initialProvider,
  onCreated,
}: AddProviderDialogProps) {
  const cancel = () => onOpenChange(false);
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-[680px]">
        <DialogHeader>
          <DialogTitle>{m.settings_providers_add_title()}</DialogTitle>
          <DialogDescription>{m.settings_providers_add_description()}</DialogDescription>
        </DialogHeader>
        <Tabs defaultValue={initialTab} key={`${initialTab}:${String(open)}`} className="gap-0">
          <TabsList className="w-full">
            <TabsTrigger value="builtin">{m.settings_providers_tab_builtin()}</TabsTrigger>
            <TabsTrigger value="registry">{m.settings_providers_tab_registry()}</TabsTrigger>
            <TabsTrigger value="custom">{m.settings_providers_tab_custom()}</TabsTrigger>
          </TabsList>
          <TabsContent value="builtin">
            <BuiltinInstanceForm
              {...(initialProvider === undefined ? {} : { initialProvider })}
              onCancel={cancel}
              onCreated={(profileId) => onCreated?.(profileId)}
            />
          </TabsContent>
          <TabsContent value="registry">
            <RegistryPanel onCancel={cancel} />
          </TabsContent>
          <TabsContent value="custom">
            <CustomAgentPanel onCancel={cancel} />
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  );
}
