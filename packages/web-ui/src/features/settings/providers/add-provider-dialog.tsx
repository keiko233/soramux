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
import Loader2 from "~icons/solar/refresh-circle-linear";
import Plus from "~icons/solar/add-linear";
import RefreshCw from "~icons/solar/refresh-linear";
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
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogHeader,
  DialogTitle,
} from "../../../components/ui/dialog";
import { Field, TextInput } from "../../../components/ui/form";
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
  initialProvider,
}: {
  readonly onCreated: (profileId: string) => void;
  readonly initialProvider?: AgentProvider;
}) {
  const createProfile = useCreateAccountProfile();
  const [provider, setProvider] = useState<AgentProvider>(
    initialProvider !== undefined && initialProvider !== AgentProvider.CUSTOM
      ? initialProvider
      : AgentProvider.CLAUDE_CODE,
  );
  const [name, setName] = useState(() => defaultName(provider));
  const [shortBadge, setShortBadge] = useState("");
  const [providerHomeDir, setProviderHomeDir] = useState("");
  const [isolatedConfigDir, setIsolatedConfigDir] = useState("");
  const [executablePath, setExecutablePath] = useState("");

  const trimmedName = name.trim();
  const badgeTooLong = shortBadge.trim().length > 4;
  const nameInvalid = trimmedName.length === 0 || trimmedName.length > 80;
  const busy = createProfile.isPending;

  const submit = () => {
    if (nameInvalid || badgeTooLong || busy) {
      return;
    }
    createProfile.mutate(
      create(CreateAccountProfileRequestSchema, {
        name: trimmedName,
        provider,
        providerId: builtinProviderId(provider),
        shortBadge: shortBadge.trim(),
        providerHomeDir: providerHomeDir.trim(),
        isolatedConfigDir: isolatedConfigDir.trim(),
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
      className="flex flex-col gap-3"
      onSubmit={(event) => {
        event.preventDefault();
        submit();
      }}
    >
      <p className="text-xs text-muted-foreground">{m.settings_providers_builtin_description()}</p>
      <div className="grid gap-2.5 sm:grid-cols-[minmax(0,1fr)_5rem]">
        <Field
          label={m.settings_providers_provider_label()}
          htmlFor="add-provider-builtin-provider"
        >
          <div className="grid grid-cols-2 gap-1 sm:grid-cols-3">
            {BUILTIN_PROVIDERS.map((option) => {
              const active = option === provider;
              return (
                <button
                  key={option}
                  type="button"
                  aria-pressed={active}
                  onClick={() => {
                    setProvider(option);
                    if (
                      name.trim().length === 0 ||
                      BUILTIN_PROVIDERS.some((p) => defaultName(p) === name.trim())
                    ) {
                      setName(defaultName(option));
                    }
                  }}
                  className={
                    active
                      ? "flex h-8 items-center gap-2 rounded-md border border-ring bg-muted px-2 text-left text-xs text-foreground"
                      : "flex h-8 items-center gap-2 rounded-md border border-border bg-input/20 px-2 text-left text-xs text-muted-foreground transition-colors hover:bg-muted hover:text-foreground"
                  }
                >
                  <AgentLogo provider={option} className="size-3.5" />
                  <span className="truncate">{defaultName(option)}</span>
                </button>
              );
            })}
          </div>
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
            className="h-8 text-xs"
          />
        </Field>
      </div>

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
          className="h-8 text-xs"
        />
      </Field>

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
          className="h-8 font-mono text-xs"
        />
      </Field>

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
          className="h-8 font-mono text-xs"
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
          className="h-8 font-mono text-xs"
        />
      </Field>

      {createProfile.error ? (
        <p role="alert" className="text-xs text-destructive">
          {describeConnectError(createProfile.error)}
        </p>
      ) : null}

      <div className="flex justify-end">
        <Button type="submit" size="sm" disabled={nameInvalid || badgeTooLong || busy}>
          {busy ? <Loader2 className="size-4 animate-spin" /> : <Plus className="size-4" />}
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
    <div className="flex items-center gap-2 py-2">
      <div className="min-w-0 flex-1">
        <p className="truncate text-xs text-foreground">{entry.name || entry.id}</p>
        <p className="truncate font-mono text-[10px] text-muted-foreground">
          registry:{entry.id} · {entry.version} · {entry.distributionKind}
        </p>
        {job !== undefined ? (
          <p
            className={
              job.state === AdapterInstallState.FAILED
                ? "mt-0.5 text-[10px] text-destructive"
                : "mt-0.5 text-[10px] text-muted-foreground"
            }
          >
            {adapterInstallStateLabel(job.state)}
            {job.message.length > 0 ? ` · ${job.message}` : ""}
          </p>
        ) : null}
      </div>
      <Badge variant={entry.installed ? "success" : "muted"}>
        {entry.installed ? m.common_installed() : m.common_not_installed()}
      </Badge>
      <Button
        type="button"
        size="sm"
        variant="outline"
        disabled={installAdapter.isPending || running || request === undefined}
        onClick={() => {
          if (request === undefined) {
            return;
          }
          installAdapter.mutate(request, { onSuccess: () => invalidateAcrossWindows("cluster") });
        }}
      >
        {running || installAdapter.isPending ? <Loader2 className="size-4 animate-spin" /> : null}
        {running || installAdapter.isPending
          ? m.settings_providers_acp_installing()
          : m.settings_providers_acp_install()}
      </Button>
    </div>
  );
}

function RegistryPanel() {
  const [query, setQuery] = useState("");
  const registry = useListAcpRegistry(query.trim());
  const sync = useSyncAcpRegistry();
  const entries = registry.data?.entries ?? [];

  return (
    <div className="flex flex-col gap-2">
      <div className="flex items-start justify-between gap-2">
        <p className="text-xs text-muted-foreground">
          {m.settings_providers_registry_description()}
        </p>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={sync.isPending}
          onClick={() => {
            sync.mutate({}, { onSuccess: () => invalidateAcrossWindows("cluster") });
          }}
        >
          {sync.isPending ? (
            <Loader2 className="size-4 animate-spin" />
          ) : (
            <RefreshCw className="size-4" />
          )}
          {m.common_sync()}
        </Button>
      </div>
      <TextInput
        value={query}
        onChange={(event) => setQuery(event.target.value)}
        placeholder={m.settings_agent_filter_registry()}
        aria-label={m.project_picker_filter_registry()}
        className="h-8 text-xs"
      />
      {sync.isError ? (
        <p className="text-[11px] text-destructive">{describeConnectError(sync.error)}</p>
      ) : null}
      {registry.isError ? (
        <p className="text-[11px] text-destructive">{describeConnectError(registry.error)}</p>
      ) : null}
      {entries.length === 0 && !registry.isPending ? (
        <p className="text-[11px] text-muted-foreground">{m.settings_agent_no_cached_registry()}</p>
      ) : null}
      <div className="max-h-[min(20rem,45vh)] divide-y divide-border overflow-y-auto">
        {entries.map((entry) => (
          <RegistryAdapterRow key={entry.id} entry={entry} />
        ))}
      </div>
    </div>
  );
}

function CustomAgentPanel() {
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
    <div className="flex flex-col gap-3">
      <p className="text-xs text-muted-foreground">{m.settings_providers_custom_description()}</p>
      <div className="grid gap-2.5 sm:grid-cols-2">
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
            className="h-8 font-mono text-xs"
          />
        </Field>
        <Field label={m.settings_agent_display_name()} htmlFor="add-provider-custom-name">
          <TextInput
            id="add-provider-custom-name"
            value={displayName}
            onChange={(event) => setDisplayName(event.target.value)}
            placeholder={m.settings_agent_display_name_placeholder()}
            className="h-8 text-xs"
          />
        </Field>
      </div>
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
          className="h-8 font-mono text-xs"
        />
      </Field>
      <div className="flex flex-wrap items-center gap-3">
        <label className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <input
            type="radio"
            name="add-provider-custom-transport"
            checked={transport === AgentTransport.ACP}
            onChange={() => setTransport(AgentTransport.ACP)}
          />
          ACP
        </label>
        <label className="flex items-center gap-1.5 text-xs text-muted-foreground">
          <input
            type="radio"
            name="add-provider-custom-transport"
            checked={transport === AgentTransport.TERMINAL}
            onChange={() => setTransport(AgentTransport.TERMINAL)}
          />
          {m.settings_agent_transport_terminal()}
        </label>
        <span className="flex-1" />
        <Button
          type="button"
          size="sm"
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
            <Loader2 className="size-4 animate-spin" />
          ) : (
            <Plus className="size-4" />
          )}
          {m.settings_agent_add()}
        </Button>
      </div>
      {error !== undefined ? <p className="text-[11px] text-destructive">{error}</p> : null}

      <div className="flex items-center justify-between gap-2 border-t border-border pt-2.5">
        <span className="text-[11px] font-medium text-muted-foreground">
          {m.settings_providers_custom_title()}
        </span>
        <Button
          type="button"
          size="sm"
          variant="ghost"
          disabled={reload.isPending}
          onClick={() => reload.mutate({}, { onSuccess: () => invalidateAcrossWindows("cluster") })}
        >
          {reload.isPending ? (
            <Loader2 className="size-4 animate-spin" />
          ) : (
            <RefreshCw className="size-4" />
          )}
          {m.settings_agent_reload_config()}
        </Button>
      </div>
      {customAgents.length === 0 ? (
        <p className="text-[11px] text-muted-foreground">{m.settings_agent_empty_description()}</p>
      ) : (
        <div className="max-h-44 divide-y divide-border overflow-y-auto">
          {customAgents.map((agent) => (
            <div key={agent.providerId} className="flex items-center gap-2 py-1.5">
              <AgentLogo
                providerId={agent.providerId}
                provider={agent.provider}
                className="size-3.5"
              />
              <span className="min-w-0 flex-1 truncate text-xs text-foreground">
                {agent.displayName || agent.providerId}
              </span>
              <Badge variant="outline">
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
                <Trash2 className="size-4" />
              </Button>
            </div>
          ))}
        </div>
      )}
      {removeCustom.isError ? (
        <p className="text-[11px] text-destructive">{describeConnectError(removeCustom.error)}</p>
      ) : null}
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
  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-2xl">
        <DialogHeader>
          <DialogTitle>{m.settings_providers_add_title()}</DialogTitle>
          <DialogDescription>{m.settings_providers_add_description()}</DialogDescription>
        </DialogHeader>
        <Tabs defaultValue={initialTab} key={`${initialTab}:${String(open)}`}>
          <TabsList className="w-full">
            <TabsTrigger value="builtin">{m.settings_providers_tab_builtin()}</TabsTrigger>
            <TabsTrigger value="registry">{m.settings_providers_tab_registry()}</TabsTrigger>
            <TabsTrigger value="custom">{m.settings_providers_tab_custom()}</TabsTrigger>
          </TabsList>
          <TabsContent value="builtin">
            <BuiltinInstanceForm
              {...(initialProvider === undefined ? {} : { initialProvider })}
              onCreated={(profileId) => onCreated?.(profileId)}
            />
          </TabsContent>
          <TabsContent value="registry">
            <RegistryPanel />
          </TabsContent>
          <TabsContent value="custom">
            <CustomAgentPanel />
          </TabsContent>
        </Tabs>
      </DialogContent>
    </Dialog>
  );
}
