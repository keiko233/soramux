// SPDX-License-Identifier: AGPL-3.0-or-later

import { RuntimeKind } from "@soramux/proto-ts";
import { useClusterInfo } from "../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "../../components/ui/select";
import { Switch } from "../../components/ui/switch";
import { m } from "../../paraglide/messages.js";
import {
  isSupportedLocale,
  SUPPORTED_LOCALES,
  switchLocaleAcrossWindows,
  useLocale,
  type AppLocale,
} from "../../platform/locale";
import { SettingsCard, SettingsCardHeader, SettingsRow, SettingsToggleRow } from "./settings-panel";

function localeDisplayName(locale: AppLocale): string {
  switch (locale) {
    case "en":
      return m.locale_name_en();
    case "zh":
      return m.locale_name_zh();
  }
}

function runtimeName(runtime: RuntimeKind): string {
  switch (runtime) {
    case RuntimeKind.HOST:
      return m.composer_runtime_host();
    case RuntimeKind.PODMAN:
      return "Podman";
    case RuntimeKind.DOCKER:
      return "Docker";
    case RuntimeKind.APPLE_CONTAINER:
      return "Apple Container";
    case RuntimeKind.WSL:
      return "WSL";
    case RuntimeKind.WIN_SANDBOX:
      return "Windows Sandbox";
    case RuntimeKind.KUBERNETES:
      return "Kubernetes";
    default:
      return m.common_unknown();
  }
}

export function ClusterOverviewSection() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const locale = useLocale();
  const info = cluster.data;
  const local = activeClusterId === LOCAL_CLUSTER_ID;

  return (
    <section className="flex flex-col gap-6">
      {cluster.isPending ? (
        <p className="text-xs text-tx3">{m.settings_cluster_loading()}</p>
      ) : null}
      {cluster.isError ? (
        <p className="text-xs text-err">{describeConnectError(cluster.error)}</p>
      ) : null}

      <SettingsCard>
        <SettingsCardHeader
          title={m.settings_cluster_identity_title()}
          description={m.settings_cluster_identity_description()}
        />
        <div>
          <SettingsRow label={m.settings_cluster_label()}>
            <span className="flex items-center gap-2">
              <span className="font-medium text-foreground">
                {info?.self?.displayName || info?.self?.clusterId || activeClusterId}
              </span>
              <span
                className={
                  local
                    ? "inline-flex h-5 items-center bg-ac px-1 text-[11px] leading-none font-medium text-ac-ink"
                    : "inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-tx2"
                }
              >
                {local ? m.settings_cluster_badge_local() : m.settings_cluster_badge_remote()}
              </span>
            </span>
          </SettingsRow>
          <SettingsRow label={m.settings_cluster_daemon_label()}>
            <span className="font-mono text-xs text-tx2">
              {info?.daemonVersion ? `soramuxd ${info.daemonVersion}` : m.common_unknown()}
            </span>
          </SettingsRow>
          <SettingsRow label={m.settings_cluster_platform_label()}>
            <span className="font-mono text-xs text-tx2">
              {info?.self?.os || "?"} · {info?.self?.arch || "?"}
            </span>
          </SettingsRow>
          <SettingsRow label={m.settings_cluster_active_sessions()}>
            <span className="text-[13px] font-medium tabular-nums text-foreground">
              {info?.activeSessions ?? "?"}
            </span>
          </SettingsRow>
          <SettingsRow label={m.settings_cluster_event_cursor()}>
            <span className="font-mono text-xs tabular-nums text-tx2">
              {info?.latestEventSeq.toString() ?? "?"}
            </span>
          </SettingsRow>
        </div>
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader
          title={m.settings_cluster_daemon_runtime_title()}
          description={m.settings_cluster_daemon_runtime_description()}
        />
        <div>
          <SettingsRow label={m.settings_cluster_runtimes()}>
            <span className="flex flex-wrap items-center gap-1.5">
              {info !== undefined && info.availableRuntimes.length > 0 ? (
                info.availableRuntimes.map((runtime) => (
                  <span
                    key={runtime}
                    className="inline-flex h-5 items-center bg-s3 px-1 text-[11px] leading-none font-medium text-ok"
                  >
                    {runtimeName(runtime)}
                  </span>
                ))
              ) : (
                <span className="text-xs text-tx3">{m.common_unknown()}</span>
              )}
            </span>
          </SettingsRow>
          <SettingsToggleRow
            title={m.settings_cluster_isolated_title()}
            description={m.settings_cluster_isolated_description()}
          >
            <Switch
              checked={info !== undefined}
              disabled
              aria-label={m.settings_cluster_isolated_aria()}
            />
          </SettingsToggleRow>
        </div>
      </SettingsCard>

      <SettingsCard>
        <SettingsToggleRow
          className="border-t-0"
          title={m.settings_cluster_event_stream_title()}
          description={m.settings_cluster_event_stream_description()}
        >
          <Switch checked disabled aria-label={m.settings_cluster_event_stream_aria()} />
        </SettingsToggleRow>
      </SettingsCard>

      <SettingsCard>
        <SettingsCardHeader
          title={m.settings_general_interface_title()}
          description={m.settings_general_interface_description()}
        />
        <SettingsToggleRow
          title={m.settings_general_language_label()}
          description={m.settings_general_language_description()}
        >
          <Select
            value={locale}
            onValueChange={(value) => {
              if (isSupportedLocale(value)) {
                switchLocaleAcrossWindows(value);
              }
            }}
          >
            <SelectTrigger
              aria-label={m.settings_general_language_label()}
              className="h-7 w-[200px]"
            >
              <SelectValue placeholder={m.settings_general_language_placeholder()} />
            </SelectTrigger>
            <SelectContent>
              {SUPPORTED_LOCALES.map((entry) => (
                <SelectItem key={entry} value={entry}>
                  {localeDisplayName(entry)}
                </SelectItem>
              ))}
            </SelectContent>
          </Select>
        </SettingsToggleRow>
      </SettingsCard>
    </section>
  );
}
