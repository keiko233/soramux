// SPDX-License-Identifier: AGPL-3.0-or-later

import { create } from "@bufbuild/protobuf";
import {
  AdapterInstallState,
  AgentTransport,
  ResolutionSource,
  RemoveCustomAgentRequestSchema,
  UpsertCustomAgentRequestSchema,
  type AgentCapability,
} from "@soramux/proto-ts";
import { useMemo, useState } from "react";
import Loader2 from "~icons/lucide/loader-2";
import Plus from "~icons/lucide/plus";
import RefreshCw from "~icons/lucide/refresh-cw";
import Trash2 from "~icons/lucide/trash-2";
import {
  adapterInstallRequest,
  adapterInstallStateLabel,
  isTerminalAdapterInstallState,
  useAdapterInstallJob,
} from "../../api/adapter-installs";
import {
  useAgentCapabilities,
  useInstallAgentAdapter,
  useListAcpRegistry,
  useReloadAgentConfig,
  useRemoveCustomAgent,
  useSyncAcpRegistry,
  useUpsertCustomAgent,
} from "../../api/cluster";
import { describeConnectError } from "../../api/errors";
import { AgentLogo } from "../../components/agent-logo";
import { Badge } from "../../components/ui/badge";
import { Button } from "../../components/ui/button";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
import { EmptyState } from "../../components/ui/empty-state";
import { Field, TextInput } from "../../components/ui/form";
import { m } from "../../paraglide/messages.js";
import { invalidateAcrossWindows } from "../../platform/use-window-lifecycle";
import { settingsAgentLabel } from "./labels";

/** Mirrors `ProviderId::parse` so the daemon never sees an invalid slug. */
const SLUG_PATTERN = /^[a-z0-9][a-z0-9._-]{0,63}$/u;

function resolutionSourceLabel(source: ResolutionSource): string {
  switch (source) {
    case ResolutionSource.USER_OVERRIDE:
      return m.settings_agent_resolution_config();
    case ResolutionSource.NATIVE_PATH:
      return m.settings_agent_resolution_path();
    case ResolutionSource.REGISTRY_CACHE:
      return m.settings_agent_resolution_cache();
    case ResolutionSource.RUNNER:
      return m.settings_agent_resolution_runner();
    case ResolutionSource.UNAVAILABLE:
      return m.settings_agent_resolution_unavailable();
    default:
      return m.settings_agent_resolution_unknown();
  }
}

function transportLabel(transport: AgentTransport): string {
  switch (transport) {
    case AgentTransport.ACP:
      return m.composer_transport_acp();
    case AgentTransport.TERMINAL:
      return m.settings_agent_transport_terminal();
    case AgentTransport.PTY:
      return m.settings_agent_transport_pty_legacy();
    default:
      return m.settings_agent_transport_auto();
  }
}

function AdapterInstallRow({ agent }: { readonly agent: AgentCapability }) {
  const installAdapter = useInstallAgentAdapter();
  const job = useAdapterInstallJob(agent.providerId);
  const running = job !== undefined && !isTerminalAdapterInstallState(job.state);
  const request = adapterInstallRequest(agent.providerId);

  return (
    <div className="mt-1.5 flex flex-wrap items-center gap-2">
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
        {running || installAdapter.isPending ? <Loader2 className="size-3 animate-spin" /> : null}
        {m.settings_agent_install_adapter()}
      </Button>
      {job !== undefined ? (
        <span
          className={
            job.state === AdapterInstallState.FAILED
              ? "text-[11px] text-destructive"
              : "text-[11px] text-muted-foreground"
          }
        >
          {adapterInstallStateLabel(job.state)}
          {job.message.length > 0 ? ` · ${job.message}` : ""}
        </span>
      ) : null}
      {installAdapter.isError ? (
        <span className="text-[11px] text-destructive">
          {describeConnectError(installAdapter.error)}
        </span>
      ) : null}
    </div>
  );
}

function CatalogRows() {
  const capabilities = useAgentCapabilities();
  const agents = useMemo(() => capabilities.data?.agents ?? [], [capabilities.data?.agents]);
  const [actionError, setActionError] = useState<string | undefined>(undefined);
  const reload = useReloadAgentConfig();
  const removeCustom = useRemoveCustomAgent();

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="flex flex-row items-start justify-between gap-3 border-b border-border px-5 py-4">
        <div className="min-w-0">
          <CardTitle className="text-sm">{m.settings_agent_catalog_title()}</CardTitle>
          <CardDescription>{m.settings_agent_catalog_description()}</CardDescription>
        </div>
        <Button
          type="button"
          size="sm"
          variant="outline"
          disabled={reload.isPending}
          onClick={() => {
            setActionError(undefined);
            reload.mutate(
              {},
              {
                onSuccess: () => invalidateAcrossWindows("cluster"),
                onError: (error) => setActionError(describeConnectError(error)),
              },
            );
          }}
        >
          {reload.isPending ? (
            <Loader2 className="size-3 animate-spin" />
          ) : (
            <RefreshCw className="size-3" />
          )}
          {m.settings_agent_reload_config()}
        </Button>
      </CardHeader>
      <CardContent className="px-0 py-0">
        {capabilities.isPending ? (
          <p className="px-5 py-3 text-xs text-muted-foreground">{m.settings_agent_loading()}</p>
        ) : null}
        {capabilities.isError ? (
          <p className="px-5 py-3 text-xs text-destructive">
            {describeConnectError(capabilities.error)}
          </p>
        ) : null}
        {actionError !== undefined ? (
          <p className="px-5 py-3 text-xs text-destructive">{actionError}</p>
        ) : null}
        {reload.isError ? (
          <p className="px-5 py-3 text-xs text-destructive">{describeConnectError(reload.error)}</p>
        ) : null}
        {!capabilities.isPending && !capabilities.isError && agents.length === 0 ? (
          <EmptyState
            className="m-5"
            title={m.settings_agent_empty_title()}
            description={m.settings_agent_empty_description()}
          />
        ) : null}
        <div className="divide-y divide-border">
          {agents.map((agent) => {
            const isCustom = agent.providerId.startsWith("custom:");
            return (
              <div key={agent.providerId} className="flex items-start gap-3 px-5 py-4">
                <span className="mt-0.5 flex size-7 shrink-0 items-center justify-center rounded-md border border-border bg-muted text-muted-foreground">
                  <AgentLogo
                    providerId={agent.providerId}
                    provider={agent.provider}
                    className="size-4"
                  />
                </span>
                <div className="min-w-0 flex-1">
                  <div className="flex flex-wrap items-center gap-2">
                    <span className="text-sm font-medium text-foreground">
                      {settingsAgentLabel(agent)}
                    </span>
                    <Badge variant={agent.acpAvailable ? "success" : "muted"}>
                      {agent.acpAvailable
                        ? m.settings_agent_acp_ready()
                        : m.settings_agent_acp_missing()}
                    </Badge>
                    <Badge variant="outline">{resolutionSourceLabel(agent.resolutionSource)}</Badge>
                    <Badge variant="outline">{transportLabel(agent.defaultTransport)}</Badge>
                  </div>
                  <p className="mt-1 truncate font-mono text-[11px] text-muted-foreground">
                    {agent.providerId}
                    {agent.version.length > 0 ? ` · ${agent.version}` : ""}
                    {agent.acpCommand.length > 0 ? ` · ${agent.acpCommand}` : ""}
                  </p>
                  {!agent.acpAvailable && agent.installHint.length > 0 ? (
                    <p className="mt-1.5 text-[11px] leading-relaxed text-warning">
                      {agent.installHint}
                    </p>
                  ) : null}
                  {agent.resolutionSource === ResolutionSource.RUNNER ||
                  (agent.installHint.length > 0 && !agent.acpAvailable) ? (
                    <AdapterInstallRow agent={agent} />
                  ) : null}
                  {isCustom ? (
                    <div className="mt-1.5">
                      <Button
                        type="button"
                        size="sm"
                        variant="ghost"
                        disabled={removeCustom.isPending}
                        onClick={() => {
                          setActionError(undefined);
                          removeCustom.mutate(
                            create(RemoveCustomAgentRequestSchema, {
                              slug: agent.providerId.slice("custom:".length),
                            }),
                            {
                              onSuccess: () => invalidateAcrossWindows("cluster"),
                              onError: (error) => setActionError(describeConnectError(error)),
                            },
                          );
                        }}
                      >
                        <Trash2 className="size-3" />
                        {m.settings_agent_remove()}
                      </Button>
                    </div>
                  ) : null}
                </div>
              </div>
            );
          })}
        </div>
      </CardContent>
    </Card>
  );
}

function CustomAgentForm() {
  const upsert = useUpsertCustomAgent();
  const [slug, setSlug] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [command, setCommand] = useState("");
  const [transport, setTransport] = useState<AgentTransport>(AgentTransport.ACP);
  const [error, setError] = useState<string | undefined>(undefined);
  const slugValid = SLUG_PATTERN.test(slug);

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="border-b border-border px-5 py-4">
        <CardTitle className="text-sm">{m.settings_agent_custom_title()}</CardTitle>
        <CardDescription>{m.settings_agent_custom_description()}</CardDescription>
      </CardHeader>
      <CardContent className="space-y-3 px-5 py-4">
        <div className="grid gap-3 sm:grid-cols-2">
          <Field
            label={m.settings_agent_slug()}
            htmlFor="custom-agent-slug"
            error={slug.length > 0 && !slugValid ? m.settings_agent_slug_invalid() : undefined}
            hint={m.settings_agent_slug_hint()}
          >
            <TextInput
              id="custom-agent-slug"
              value={slug}
              onChange={(event) => setSlug(event.target.value)}
              placeholder={m.settings_agent_slug_placeholder()}
              className="h-8 font-mono text-xs"
            />
          </Field>
          <Field label={m.settings_agent_display_name()} htmlFor="custom-agent-name">
            <TextInput
              id="custom-agent-name"
              value={displayName}
              onChange={(event) => setDisplayName(event.target.value)}
              placeholder={m.settings_agent_display_name_placeholder()}
              className="h-8 text-xs"
            />
          </Field>
        </div>
        <Field
          label={m.settings_agent_command()}
          htmlFor="custom-agent-command"
          hint={m.settings_agent_command_hint()}
        >
          <TextInput
            id="custom-agent-command"
            value={command}
            onChange={(event) => setCommand(event.target.value)}
            placeholder={m.settings_agent_command_placeholder()}
            className="h-8 font-mono text-xs"
          />
        </Field>
        <div className="flex flex-wrap items-center gap-3">
          <label className="flex items-center gap-2 text-xs text-muted-foreground">
            <input
              type="radio"
              name="custom-agent-transport"
              checked={transport === AgentTransport.ACP}
              onChange={() => setTransport(AgentTransport.ACP)}
            />
            ACP
          </label>
          <label className="flex items-center gap-2 text-xs text-muted-foreground">
            <input
              type="radio"
              name="custom-agent-transport"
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
              <Loader2 className="size-3 animate-spin" />
            ) : (
              <Plus className="size-3" />
            )}
            {m.settings_agent_add()}
          </Button>
        </div>
        {error !== undefined ? <p className="text-[11px] text-destructive">{error}</p> : null}
      </CardContent>
    </Card>
  );
}

function RegistryPanel() {
  const [query, setQuery] = useState("");
  const registry = useListAcpRegistry(query.trim());
  const sync = useSyncAcpRegistry();
  const entries = registry.data?.entries ?? [];

  return (
    <Card className="gap-0 py-0">
      <CardHeader className="flex flex-row items-start justify-between gap-3 border-b border-border px-5 py-4">
        <div className="min-w-0">
          <CardTitle className="text-sm">{m.settings_agent_registry_title()}</CardTitle>
          <CardDescription>{m.settings_agent_registry_description()}</CardDescription>
        </div>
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
            <Loader2 className="size-3 animate-spin" />
          ) : (
            <RefreshCw className="size-3" />
          )}
          {m.common_sync()}
        </Button>
      </CardHeader>
      <CardContent className="space-y-2 px-5 py-4">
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
          <p className="text-[11px] text-muted-foreground">
            {m.settings_agent_no_cached_registry()}
          </p>
        ) : null}
        <div className="divide-y divide-border">
          {entries.map((entry) => (
            <div key={entry.id} className="flex items-center gap-2 py-2">
              <div className="min-w-0 flex-1">
                <p className="truncate text-xs text-foreground">{entry.name || entry.id}</p>
                <p className="truncate font-mono text-[10px] text-muted-foreground">
                  registry:{entry.id} · {entry.version} · {entry.distributionKind}
                </p>
              </div>
              <Badge variant={entry.installed ? "success" : "muted"}>
                {entry.installed ? m.common_installed() : m.common_not_installed()}
              </Badge>
            </div>
          ))}
        </div>
      </CardContent>
    </Card>
  );
}

export function AgentsSettingsSection() {
  return (
    <section className="space-y-4">
      <CatalogRows />
      <CustomAgentForm />
      <RegistryPanel />
    </section>
  );
}
