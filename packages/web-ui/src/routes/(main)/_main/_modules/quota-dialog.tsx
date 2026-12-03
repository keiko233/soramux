// SPDX-License-Identifier: AGPL-3.0-or-later

import { useEffect, useMemo, useRef, useState } from "react";
import {
  AgentProvider,
  type AccountProfile,
  type QuotaSnapshot,
  type QuotaWindow,
  type UsageSummaryResponse,
} from "@soramux/proto-ts";
import {
  useAccounts,
  useQuotaSnapshots,
  useRefreshAllQuotas,
  useRefreshQuota,
  useUsageSummary,
} from "../../../../api/accounts";
import { describeConnectError } from "../../../../api/errors";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../../components/ui/dialog";
import { Progress } from "../../../../components/ui/progress";
import { Switch } from "../../../../components/ui/switch";
import { Tabs, TabsContent, TabsList, TabsTrigger } from "../../../../components/ui/tabs";
import { cn } from "../../../../components/ui/cn";
import { effectiveAccountBadge } from "../../../../features/settings/account-badge";
import { m } from "../../../../paraglide/messages.js";
import { useLocale } from "../../../../platform/locale";
import { useWindowHost } from "../../../../platform/window-host-provider";
import {
  nextProbeCountdownMinutes,
  quotaCooldownRemainingMs,
  quotaSourceKind,
  quotaSourceLabel,
  quotaWindowIsExpired,
} from "./quota-format";

const PROVIDER_TABS: readonly { readonly id: string; readonly label: string }[] = [
  {
    id: "claude",
    get label() {
      return "Claude Code";
    },
  },
  {
    id: "codex",
    get label() {
      return "Codex";
    },
  },
  {
    id: "other",
    get label() {
      return m.quota_others();
    },
  },
];

const PROVIDER_GROUP: Record<string, readonly AgentProvider[]> = {
  claude: [AgentProvider.CLAUDE_CODE],
  codex: [AgentProvider.CODEX],
  other: [
    AgentProvider.ANTIGRAVITY,
    AgentProvider.OPENCODE,
    AgentProvider.CURSOR,
    AgentProvider.CUSTOM,
    AgentProvider.UNSPECIFIED,
  ],
};

function providerTabFor(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "claude";
    case AgentProvider.CODEX:
      return "codex";
    default:
      return "other";
  }
}

function percent(value: number): number {
  return Math.min(100, Math.max(0, value));
}

function quotaWindowLabel(name: string): string {
  const normalized = name.toLowerCase();
  if (
    normalized.includes("5h") ||
    normalized.includes("5-hour") ||
    normalized.includes("session")
  ) {
    return m.quota_window_5h();
  }
  if (normalized.includes("week")) {
    return m.quota_window_weekly();
  }
  if (normalized.includes("month")) {
    return m.quota_window_monthly();
  }
  return name || m.quota_window_fallback();
}

function resetLabel(resetsAtUnixMs: bigint, nowMs: number, format: Intl.DateTimeFormat): string {
  const remaining = Number(resetsAtUnixMs) - nowMs;
  if (remaining <= 0) {
    return m.quota_resetting();
  }
  const minutes = Math.ceil(remaining / 60_000);
  if (minutes < 60) {
    return m.quota_reset_in_minutes({ count: minutes });
  }
  const hours = Math.floor(minutes / 60);
  const rest = minutes % 60;
  if (hours < 24) {
    return rest > 0
      ? m.quota_reset_in_hours_minutes({ hours, minutes: rest })
      : m.quota_reset_in_hours({ count: hours });
  }
  return format.format(new Date(Number(resetsAtUnixMs)));
}

function lastUpdatedLabel(fetchedUnixMs: bigint, nowMs: number): string {
  const fetched = Number(fetchedUnixMs);
  if (fetched <= 0) {
    return m.quota_last_updated_unknown();
  }
  const elapsed = Math.max(0, nowMs - fetched);
  const minutes = Math.floor(elapsed / 60_000);
  if (minutes < 1) {
    return m.quota_last_updated_just_now();
  }
  if (minutes < 60) {
    return m.quota_last_updated_minutes({ minutes });
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 24) {
    return m.quota_last_updated_hours({ hours });
  }
  return m.quota_last_updated_days({ days: Math.floor(hours / 24) });
}

function compactTokenCount(tokens: number, locale: string): string {
  return new Intl.NumberFormat(locale, {
    notation: "compact",
    maximumFractionDigits: 1,
  }).format(tokens);
}

function usageTotals(summary: UsageSummaryResponse | undefined): {
  readonly tokens: number;
  readonly usd: number;
} {
  const tokens = (summary?.rows ?? []).reduce(
    (total, row) =>
      total +
      Number(row.inputTokens) +
      Number(row.outputTokens) +
      Number(row.cacheReadTokens) +
      Number(row.cacheWriteTokens),
    0,
  );
  return { tokens, usd: summary?.totalEstimatedApiUsd ?? 0 };
}

function QuotaSourceBadge({ snapshot }: { readonly snapshot: QuotaSnapshot }) {
  const kind = quotaSourceKind(snapshot);
  return (
    <Badge
      variant={
        kind === "rate-limited"
          ? "warning"
          : kind === "unauthenticated"
            ? "destructive"
            : kind === "unavailable"
              ? "muted"
              : "outline"
      }
      className="h-4 px-1.5 text-[10px] font-normal"
    >
      {quotaSourceLabel(snapshot)}
    </Badge>
  );
}

function QuotaMeter({
  window,
  nowMs,
  format,
}: {
  readonly window: QuotaWindow;
  readonly nowMs: number;
  readonly format: Intl.DateTimeFormat;
}) {
  const used = percent(window.usedPercent);
  const hot = used >= 80;
  const expired = quotaWindowIsExpired(window.resetsAtUnixMs, nowMs);
  const label = quotaWindowLabel(window.windowName);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-baseline gap-2 text-[13px]">
        <span className="flex-1 text-muted-foreground">{label}</span>
        {expired ? (
          <span className="text-xs text-muted-foreground">{m.quota_reset_refresh()}</span>
        ) : (
          <>
            <span className={cn("font-medium", hot ? "text-warning" : "text-foreground")}>
              {used.toFixed(0)}%
            </span>
            <span className="text-xs text-muted-foreground">
              {m.quota_resets({ time: resetLabel(window.resetsAtUnixMs, nowMs, format) })}
            </span>
          </>
        )}
      </div>
      <Progress
        value={expired ? 0 : used}
        aria-label={m.quota_window_usage_aria({ label })}
        className={cn(
          "h-1.5 bg-muted",
          hot && !expired && "[&_[data-slot=progress-indicator]]:bg-warning",
        )}
      />
    </div>
  );
}

function LocalUsageSummary({
  profileId,
  name,
  enabled,
}: {
  readonly profileId: string;
  readonly name: string;
  readonly enabled: boolean;
}) {
  const summary = useUsageSummary(profileId, enabled);
  const locale = useLocale();
  const totals = usageTotals(summary.data);
  if (summary.isPending) {
    return <p className="text-xs text-muted-foreground">{m.quota_loading()}</p>;
  }
  if (summary.isError) {
    return <p className="text-xs text-muted-foreground">{m.quota_summary_unavailable()}</p>;
  }
  const tokens = compactTokenCount(totals.tokens, locale);
  const usd = totals.usd.toFixed(2);
  return (
    <p
      className="text-xs text-muted-foreground"
      aria-label={m.quota_local_usage_aria({ name, tokens, usd })}
    >
      {m.quota_local_usage({ tokens, usd })}
    </p>
  );
}

function AccountQuotaCard({
  account,
  snapshot,
  active,
  nowMs,
  format,
}: {
  readonly account: AccountProfile;
  readonly snapshot: QuotaSnapshot | undefined;
  readonly active: boolean;
  readonly nowMs: number;
  readonly format: Intl.DateTimeFormat;
}) {
  const refreshQuota = useRefreshQuota();
  const windows = snapshot?.windows ?? [];
  const cooldownMs = snapshot === undefined ? 0 : quotaCooldownRemainingMs(snapshot, nowMs);
  const cooldown = cooldownMs > 0 ? nextProbeCountdownMinutes(cooldownMs) : undefined;
  const badge = effectiveAccountBadge(account.shortBadge, account.name);
  return (
    <div className="flex flex-col gap-3 rounded-xl border border-border p-3.5">
      <div className="flex items-center gap-2">
        {badge.length > 0 ? (
          <span
            aria-label={m.account_badge_aria({ badge })}
            className="flex size-5 shrink-0 items-center justify-center rounded bg-muted font-mono text-[9px] font-semibold text-foreground"
          >
            {badge}
          </span>
        ) : null}
        <span className="truncate text-sm font-medium">{account.name}</span>
        {active ? (
          <Badge variant="outline" className="h-5 border-border px-1.5 text-[11px] font-normal">
            {m.quota_in_use()}
          </Badge>
        ) : null}
        {snapshot === undefined ? null : <QuotaSourceBadge snapshot={snapshot} />}
        <span className="flex-1" />
        <span className="text-xs text-muted-foreground">{providerName(account.provider)}</span>
        <Button
          variant="ghost"
          size="icon-sm"
          aria-label={m.quota_refresh({ name: account.name })}
          title={
            cooldown === undefined
              ? m.quota_refresh({ name: account.name })
              : m.quota_cooldown_short({ minutes: cooldown })
          }
          disabled={refreshQuota.isPending || cooldown !== undefined}
          onClick={() => {
            void refreshQuota
              .mutateAsync({ profileId: account.profileId, force: true })
              .catch(() => undefined);
          }}
          className="text-muted-foreground"
        >
          <RefreshIcon spinning={refreshQuota.isPending} />
        </Button>
      </div>

      <div className="flex items-center gap-2 text-[10px] text-muted-foreground">
        <span>{lastUpdatedLabel(snapshot?.fetchedUnixMs ?? 0n, nowMs)}</span>
        {cooldown === undefined ? null : (
          <>
            <span aria-hidden="true">·</span>
            <span>{m.quota_cooldown({ minutes: cooldown })}</span>
          </>
        )}
      </div>

      {windows.length > 0 ? (
        windows.map((window, index) => (
          <QuotaMeter
            key={`${account.profileId}-${window.windowName}-${index}`}
            window={window}
            nowMs={nowMs}
            format={format}
          />
        ))
      ) : (
        <LocalUsageSummary profileId={account.profileId} name={account.name} enabled={true} />
      )}

      {refreshQuota.error ? (
        <p className="text-[11px] text-destructive">{describeConnectError(refreshQuota.error)}</p>
      ) : null}
    </div>
  );
}

function providerName(provider: AgentProvider): string {
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return m.quota_provider_max_plan();
    case AgentProvider.CODEX:
      return m.quota_provider_plus_plan();
    case AgentProvider.ANTIGRAVITY:
      return "Antigravity";
    case AgentProvider.OPENCODE:
      return m.quota_provider_api_key();
    case AgentProvider.CURSOR:
      return "Cursor";
    default:
      return m.quota_provider_default();
  }
}

function RefreshIcon({ spinning }: { readonly spinning: boolean }) {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
      strokeLinejoin="round"
      className={spinning ? "animate-spin" : undefined}
      aria-hidden="true"
    >
      <path d="M21 12a9 9 0 0 0-9-9 9.75 9.75 0 0 0-6.74 2.74L3 8" />
      <path d="M3 3v5h5" />
      <path d="M3 12a9 9 0 0 0 9 9 9.75 9.75 0 0 0 6.74-2.74L21 16" />
      <path d="M16 16h5v5" />
    </svg>
  );
}

export function QuotaDialog({
  open,
  onOpenChange,
}: {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
}) {
  const { openWindow } = useWindowHost();
  const accounts = useAccounts();
  const snapshots = useQuotaSnapshots([]);
  const refreshAll = useRefreshAllQuotas();
  const locale = useLocale();
  const [tab, setTab] = useState("claude");
  const [autoSwitch, setAutoSwitch] = useState(true);
  // TODO(wave-2): persist auto-switch once the daemon exposes an account policy.
  const [nowMs, setNowMs] = useState(() => Date.now());
  const autoRefreshAttempted = useRef(false);

  useEffect(() => {
    const interval = globalThis.setInterval(() => {
      setNowMs(Date.now());
    }, 30_000);
    return () => globalThis.clearInterval(interval);
  }, []);

  useEffect(() => {
    if (!open) {
      autoRefreshAttempted.current = false;
      return;
    }
    if (autoRefreshAttempted.current) {
      return;
    }
    autoRefreshAttempted.current = true;
    void refreshAll.mutateAsync({ force: false, profileIds: [] }).catch(() => undefined);
  }, [open, refreshAll]);

  const format = useMemo(
    () =>
      new Intl.DateTimeFormat(locale, {
        weekday: "short",
        hour: "2-digit",
        minute: "2-digit",
      }),
    [locale],
  );

  const accountRows = useMemo(() => {
    const snapshotByProfile = new Map(
      (snapshots.data?.snapshots ?? []).map((snapshot) => [snapshot.profileId, snapshot]),
    );
    return (accounts.data?.accounts ?? [])
      .filter((account) => (PROVIDER_GROUP[tab] ?? []).includes(account.provider))
      .map((account) => ({
        account,
        snapshot: snapshotByProfile.get(account.profileId),
      }));
  }, [accounts.data?.accounts, snapshots.data?.snapshots, tab]);

  const activeProfileId =
    accountRows.find((row) => row.snapshot?.rateLimited !== true)?.account.profileId ??
    accountRows[0]?.account.profileId;

  const tabCounts = useMemo(() => {
    const counts: Record<string, number> = { claude: 0, codex: 0, other: 0 };
    for (const account of accounts.data?.accounts ?? []) {
      counts[providerTabFor(account.provider)] =
        (counts[providerTabFor(account.provider)] ?? 0) + 1;
    }
    return counts;
  }, [accounts.data?.accounts]);

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="max-w-[560px] gap-3 p-0">
        <DialogHeader className="px-5 pt-5 pb-0">
          <div className="flex items-start gap-2">
            <div className="min-w-0 flex-1">
              <DialogTitle className="text-base">{m.quota_title()}</DialogTitle>
              <DialogDescription>{m.quota_description()}</DialogDescription>
            </div>
            <Button
              variant="outline"
              size="sm"
              disabled={refreshAll.isPending}
              onClick={() => {
                void refreshAll.mutateAsync({ force: true, profileIds: [] }).catch(() => undefined);
              }}
            >
              <RefreshIcon spinning={refreshAll.isPending} />
              {m.quota_refresh_all()}
            </Button>
          </div>
        </DialogHeader>

        <Tabs value={tab} onValueChange={setTab} className="flex flex-col gap-3">
          <TabsList aria-label={m.quota_provider_aria()} className="mx-5 grid grid-cols-3 bg-card">
            {PROVIDER_TABS.map((providerTab) => {
              const count = tabCounts[providerTab.id] ?? 0;
              return (
                <TabsTrigger
                  key={providerTab.id}
                  value={providerTab.id}
                  className="h-8 gap-1.5 text-[13px] data-[state=active]:bg-secondary"
                >
                  {providerTab.label}
                  {count > 0 ? (
                    <span className="text-[10px] text-muted-foreground">{count}</span>
                  ) : null}
                </TabsTrigger>
              );
            })}
          </TabsList>

          <TabsContent
            value={tab}
            className="flex max-h-[380px] flex-col gap-3 overflow-y-auto px-5 pt-1 pb-1"
          >
            {accounts.isPending || snapshots.isPending ? (
              <p className="px-1 py-3 text-xs text-muted-foreground">{m.quota_loading()}</p>
            ) : null}
            {accounts.isError || snapshots.isError ? (
              <p className="px-1 py-3 text-xs text-destructive">
                {describeConnectError(accounts.error ?? snapshots.error)}
              </p>
            ) : null}
            {!accounts.isPending && !snapshots.isPending && accountRows.length === 0 ? (
              <p className="rounded-xl border border-dashed border-border px-3 py-6 text-center text-xs text-muted-foreground">
                {m.quota_no_accounts()}
              </p>
            ) : null}
            {accountRows.map(({ account, snapshot }) => (
              <AccountQuotaCard
                key={account.profileId}
                account={account}
                snapshot={snapshot}
                active={activeProfileId === account.profileId}
                nowMs={nowMs}
                format={format}
              />
            ))}
          </TabsContent>
        </Tabs>

        <div className="mx-5 mt-2 flex items-center gap-3 rounded-lg bg-card px-3.5 py-3">
          <div className="flex flex-1 flex-col gap-0.5">
            <span className="text-[13px] font-medium">{m.quota_auto_switch()}</span>
            <span className="text-xs text-muted-foreground">
              {m.quota_auto_switch_description()}
            </span>
          </div>
          <Switch
            checked={autoSwitch}
            onCheckedChange={setAutoSwitch}
            aria-label={m.quota_auto_switch()}
          />
        </div>

        {refreshAll.error ? (
          <p className="px-5 text-xs text-destructive">{describeConnectError(refreshAll.error)}</p>
        ) : null}

        <DialogFooter className="mt-1 flex-row items-center px-5 pt-2 pb-5 sm:justify-start">
          <span className="flex-1 text-xs text-muted-foreground">
            {snapshots.dataUpdatedAt > 0 ? m.quota_live() : m.quota_waiting()}
          </span>
          <Button
            variant="outline"
            size="sm"
            onClick={() => openWindow({ kind: "settings", path: "/settings/accounts" })}
          >
            {m.quota_manage_accounts()}
          </Button>
          <Button size="sm" onClick={() => onOpenChange(false)}>
            {m.common_done()}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
