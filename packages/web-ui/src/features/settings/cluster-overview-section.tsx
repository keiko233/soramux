// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ReactNode } from "react";
import { useClusterInfo } from "../../api/cluster";
import { LOCAL_CLUSTER_ID, useActiveClusterId } from "../../api/cluster-selection";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/badge";
import {
  Card,
  CardContent,
  CardDescription,
  CardHeader,
  CardTitle,
} from "../../components/ui/card";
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

function localeDisplayName(locale: AppLocale): string {
  switch (locale) {
    case "en":
      return m.locale_name_en();
    case "zh":
      return m.locale_name_zh();
  }
}

export function ClusterOverviewSection() {
  const cluster = useClusterInfo();
  const activeClusterId = useActiveClusterId();
  const locale = useLocale();
  const info = cluster.data;

  return (
    <section className="space-y-4">
      {cluster.isPending ? (
        <p className="text-xs text-muted-foreground">{m.settings_cluster_loading()}</p>
      ) : null}
      {cluster.isError ? (
        <p className="text-xs text-destructive">{describeConnectError(cluster.error)}</p>
      ) : null}

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <div className="flex flex-wrap items-start justify-between gap-2">
            <div>
              <CardTitle className="text-sm">{m.settings_cluster_identity_title()}</CardTitle>
              <CardDescription className="mt-1">
                {m.settings_cluster_identity_description()}
              </CardDescription>
            </div>
            <Badge variant={activeClusterId === LOCAL_CLUSTER_ID ? "muted" : "secondary"}>
              {activeClusterId === LOCAL_CLUSTER_ID
                ? m.settings_cluster_badge_local()
                : m.settings_cluster_badge_remote()}
            </Badge>
          </div>
        </CardHeader>
        <CardContent className="grid gap-x-6 gap-y-3 px-5 py-4 text-xs sm:grid-cols-2">
          <Detail
            label={m.settings_cluster_label()}
            value={info?.self?.displayName || info?.self?.clusterId || "local"}
          />
          <Detail
            label={m.settings_cluster_daemon_label()}
            value={info?.daemonVersion || m.common_unknown()}
            mono
          />
          <Detail
            label={m.settings_cluster_platform_label()}
            value={`${info?.self?.os || "?"}/${info?.self?.arch || "?"}`}
            mono
          />
          <Detail
            label={m.settings_cluster_event_cursor()}
            value={info?.latestEventSeq.toString() ?? "?"}
            mono
          />
          <Detail
            label={m.settings_cluster_active_sessions()}
            value={String(info?.activeSessions ?? "?")}
          />
          <Detail
            label={m.settings_cluster_runtimes()}
            value={String(info?.availableRuntimes.length ?? "?")}
          />
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">{m.settings_cluster_daemon_runtime_title()}</CardTitle>
          <CardDescription>{m.settings_cluster_daemon_runtime_description()}</CardDescription>
        </CardHeader>
        <CardContent className="divide-y divide-border px-5 py-0">
          <SettingRow
            title={m.settings_cluster_event_stream_title()}
            description={m.settings_cluster_event_stream_description()}
          >
            <Switch checked disabled aria-label={m.settings_cluster_event_stream_aria()} />
          </SettingRow>
          <SettingRow
            title={m.settings_cluster_isolated_title()}
            description={m.settings_cluster_isolated_description()}
          >
            <Switch
              checked={info !== undefined}
              disabled
              aria-label={m.settings_cluster_isolated_aria()}
            />
          </SettingRow>
        </CardContent>
      </Card>

      <Card className="gap-0 py-0">
        <CardHeader className="border-b border-border px-5 py-4">
          <CardTitle className="text-sm">{m.settings_general_interface_title()}</CardTitle>
          <CardDescription>{m.settings_general_interface_description()}</CardDescription>
        </CardHeader>
        <CardContent className="divide-y divide-border px-5 py-0">
          <SettingRow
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
              <SelectTrigger aria-label={m.settings_general_language_label()} className="w-36">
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
          </SettingRow>
        </CardContent>
      </Card>
    </section>
  );
}

function Detail({
  label,
  value,
  mono = false,
}: {
  readonly label: string;
  readonly value: string;
  readonly mono?: boolean;
}) {
  return (
    <div className="min-w-0">
      <p className="text-[11px] text-muted-foreground">{label}</p>
      <p
        className={["mt-0.5 truncate text-foreground", mono ? "font-mono text-[11px]" : ""].join(
          " ",
        )}
      >
        {value}
      </p>
    </div>
  );
}

function SettingRow({
  title,
  description,
  children,
}: {
  readonly title: string;
  readonly description: string;
  readonly children: ReactNode;
}) {
  return (
    <div className="flex items-center gap-4 py-3">
      <div className="min-w-0 flex-1 space-y-0.5">
        <p className="text-[13px] font-medium text-foreground">{title}</p>
        <p className="text-xs text-muted-foreground">{description}</p>
      </div>
      {children}
    </div>
  );
}
