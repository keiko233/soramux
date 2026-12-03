// SPDX-License-Identifier: AGPL-3.0-or-later

import {
  AgentProvider,
  type AccountProfile,
  type QuotaSnapshot,
  type QuotaWindow,
  type UsageSummaryResponse,
} from "@soramux/proto-ts";
import { useEffect, useMemo, useRef, useState } from "react";
import XIcon from "~icons/solar/close-linear";
import Layers from "~icons/solar/layers-linear";
import UserIcon from "~icons/solar/user-linear";
import {
  useAccounts,
  useQuotaSnapshots,
  useRefreshAllQuotas,
  useRefreshQuota,
  useUsageSummary,
} from "../../../../api/accounts";
import { describeConnectError } from "../../../../api/errors";
import { AgentLogo } from "../../../../components/agent-logo";
import { Badge } from "../../../../components/ui/badge";
import { Button } from "../../../../components/ui/button";
import { cn } from "../../../../components/ui/cn";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "../../../../components/ui/dialog";
import { Progress } from "../../../../components/ui/progress";
import { Switch } from "../../../../components/ui/switch";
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

type QuotaMeterTone = "ok" | "warn" | "err";

const QUOTA_VALUE_TEXT: Record<QuotaMeterTone, string> = {
  ok: "text-tx",
  warn: "text-warning",
  err: "text-err",
};

const PROVIDER_TABS: readonly {
  readonly id: string;
  readonly label: string;
  readonly provider?: AgentProvider;
}[] = [
  {
    id: "claude",
    get label() {
      return "Claude";
    },
    provider: AgentProvider.CLAUDE_CODE,
  },
  {
    id: "codex",
    get label() {
      return "Codex";
    },
    provider: AgentProvider.CODEX,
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

function percent(value: number): number {
  return Math.min(100, Math.max(0, value));
}

function quotaMeterTone(usedPercent: number): QuotaMeterTone {
  if (usedPercent >= 95) {
    return "err";
  }
  if (usedPercent >= 75) {
    return "warn";
  }
  return "ok";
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
  const expired = quotaWindowIsExpired(window.resetsAtUnixMs, nowMs);
  const tone = quotaMeterTone(used);
  const label = quotaWindowLabel(window.windowName);
  return (
    <div className="flex flex-col gap-1.5">
      <div className="flex items-baseline justify-between gap-3 text-xs">
        <span className="text-tx2">{label}</span>
        {expired ? (
          <span className="text-tx3">{m.quota_reset_refresh()}</span>
        ) : (
          <span className="tabular-nums">
            <span className={cn("font-medium", QUOTA_VALUE_TEXT[tone])}>{used.toFixed(0)}%</span>{" "}
            <span className="text-tx3">
              · {m.quota_resets({ time: resetLabel(window.resetsAtUnixMs, nowMs, format) })}
            </span>
          </span>
        )}
      </div>
      <Progress
        value={expired ? 0 : used}
        tone={expired ? "default" : tone}
        aria-label={m.quota_window_usage_aria({ label })}
        className="h-1 bg-s3"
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
    return <p className="text-xs text-tx3">{m.quota_loading()}</p>;
  }
  if (summary.isError) {
    return <p className="text-xs text-tx3">{m.quota_summary_unavailable()}</p>;
  }
  const tokens = compactTokenCount(totals.tokens, locale);
  const usd = totals.usd.toFixed(2);
  return (
    <p className="text-xs text-tx3" aria-label={m.quota_local_usage_aria({ name, tokens, usd })}>
      {m.quota_local_usage({ tokens, usd })}
    </p>
  );
}

function quotaSourceState(snapshot: QuotaSnapshot):
  | {
      readonly label: string;
      readonly className: string;
    }
  | undefined {
  switch (quotaSourceKind(snapshot)) {
    case "rate-limited":
      return { label: quotaSourceLabel(snapshot), className: "text-warning" };
    case "unauthenticated":
      return { label: quotaSourceLabel(snapshot), className: "text-err" };
    case "unavailable":
      return { label: quotaSourceLabel(snapshot), className: "text-tx3" };
    default:
      return undefined;
  }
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
  const source = snapshot === undefined ? undefined : quotaSourceState(snapshot);
  const subscription =
    account.provider === AgentProvider.CLAUDE_CODE ||
    account.provider === AgentProvider.CODEX ||
    account.provider === AgentProvider.ANTIGRAVITY;
  return (
    <div className="flex flex-col gap-3 bg-s1 p-4">
      <div className="flex items-center gap-2.5">
        {badge.length > 0 ? (
          <span
            aria-label={m.account_badge_aria({ badge })}
            className="flex size-5 shrink-0 items-center justify-center bg-s3 font-mono text-[9px] font-semibold text-tx"
          >
            {badge}
          </span>
        ) : null}
        <span className="min-w-0 truncate text-sm font-medium text-tx">{account.name}</span>
        <Badge variant={subscription ? "ac" : "muted"} className="h-5 shrink-0 px-1.5">
          {providerName(account.provider)}
        </Badge>
        {active ? (
          <span className="shrink-0 text-[11px] font-medium text-success">{m.quota_in_use()}</span>
        ) : null}
        {source === undefined ? null : (
          <span className={cn("shrink-0 text-[11px]", source.className)}>{source.label}</span>
        )}
        <span className="flex-1" />
        <Button
          variant="ghost"
          size="icon-xs"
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
          className="shrink-0 text-tx3 hover:bg-s2 hover:text-tx"
        >
          <RefreshIcon spinning={refreshQuota.isPending} />
        </Button>
      </div>

      <div className="flex items-center gap-2 text-[10px] text-tx3">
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
        <div className="flex flex-col gap-1.5">
          <LocalUsageSummary profileId={account.profileId} name={account.name} enabled={true} />
          <p className="text-xs text-tx3">{m.quota_no_windows()}</p>
        </div>
      )}

      {refreshQuota.error ? (
        <p className="text-[11px] text-err">{describeConnectError(refreshQuota.error)}</p>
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
  const inUseRows = accountRows.filter((row) => row.account.profileId === activeProfileId);
  const otherRows = accountRows.filter((row) => row.account.profileId !== activeProfileId);

  const renderCards = (rows: typeof accountRows) =>
    rows.map(({ account, snapshot }) => (
      <AccountQuotaCard
        key={account.profileId}
        account={account}
        snapshot={snapshot}
        active={activeProfileId === account.profileId}
        nowMs={nowMs}
        format={format}
      />
    ));

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent showCloseButton={false} className="max-h-[90vh] gap-0 p-0 sm:max-w-[640px]">
        <DialogHeader className="gap-1 px-6 pt-6 pb-4">
          <div className="flex items-center gap-2.5">
            <DialogTitle className="min-w-0 flex-1 text-base">{m.quota_title()}</DialogTitle>
            <span className="flex shrink-0 items-center gap-1.5 text-xs text-tx3">
              <span
                className={cn(
                  "size-1.5",
                  snapshots.dataUpdatedAt > 0 ? "bg-success pulse-dot" : "bg-status-idle",
                )}
                aria-hidden="true"
              />
              {snapshots.dataUpdatedAt > 0 ? m.quota_live() : m.quota_waiting()}
            </span>
            <Button
              variant="ghost"
              size="icon-sm"
              aria-label={m.quota_refresh_all()}
              title={m.quota_refresh_all()}
              disabled={refreshAll.isPending}
              onClick={() => {
                void refreshAll.mutateAsync({ force: true, profileIds: [] }).catch(() => undefined);
              }}
              className="shrink-0 text-tx3 hover:bg-s2 hover:text-tx"
            >
              <RefreshIcon spinning={refreshAll.isPending} />
            </Button>
            <DialogClose asChild>
              <Button
                variant="ghost"
                size="icon-sm"
                aria-label={m.ui_close()}
                className="shrink-0 text-tx3 hover:bg-s2 hover:text-tx"
              >
                <XIcon className="size-4" aria-hidden="true" />
              </Button>
            </DialogClose>
          </div>
          <DialogDescription>{m.quota_description()}</DialogDescription>
        </DialogHeader>

        <div className="px-6 pb-3">
          <div role="tablist" aria-label={m.quota_provider_aria()} className="inline-flex bg-s2">
            {PROVIDER_TABS.map((providerTab) => {
              const active = tab === providerTab.id;
              return (
                <button
                  key={providerTab.id}
                  type="button"
                  role="tab"
                  aria-selected={active}
                  onClick={() => setTab(providerTab.id)}
                  className={cn(
                    "inline-flex h-6 items-center gap-2 px-3 text-xs font-medium transition-colors",
                    active ? "bg-ac text-ac-ink" : "text-tx2 hover:bg-s3 hover:text-tx",
                  )}
                >
                  {providerTab.provider === undefined ? (
                    <Layers className="size-3.5" aria-hidden="true" />
                  ) : (
                    <AgentLogo provider={providerTab.provider} className="size-4" />
                  )}
                  {providerTab.label}
                </button>
              );
            })}
          </div>
        </div>

        <div className="flex max-h-[380px] flex-col gap-3 overflow-y-auto px-6 pb-4">
          {accounts.isPending || snapshots.isPending ? (
            <p className="px-1 py-3 text-xs text-tx3">{m.quota_loading()}</p>
          ) : null}
          {accounts.isError || snapshots.isError ? (
            <p className="px-1 py-3 text-xs text-err">
              {describeConnectError(accounts.error ?? snapshots.error)}
            </p>
          ) : null}
          {!accounts.isPending && !snapshots.isPending && accountRows.length === 0 ? (
            <p className="bg-s1 px-3 py-6 text-center text-xs text-tx3">{m.quota_no_accounts()}</p>
          ) : null}
          {inUseRows.length > 0 ? (
            <section className="flex flex-col gap-2">
              <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.quota_in_use()}
              </span>
              {renderCards(inUseRows)}
            </section>
          ) : null}
          {otherRows.length > 0 ? (
            <section className="flex flex-col gap-2">
              <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
                {m.quota_others()}
              </span>
              {renderCards(otherRows)}
            </section>
          ) : null}
        </div>

        <div className="flex items-center gap-3 border-t border-background px-6 py-3.5">
          <div className="flex min-w-0 flex-1 flex-col gap-0.5">
            <span className="text-[13px] font-medium text-tx">{m.quota_auto_switch()}</span>
            <span className="text-xs text-tx3">{m.quota_auto_switch_description()}</span>
          </div>
          <Switch
            checked={autoSwitch}
            onCheckedChange={setAutoSwitch}
            aria-label={m.quota_auto_switch()}
          />
        </div>

        {refreshAll.error ? (
          <p className="px-6 pt-2 text-xs text-err">{describeConnectError(refreshAll.error)}</p>
        ) : null}

        <DialogFooter className="items-center justify-between px-6 py-4">
          <Button
            variant="ghost"
            size="sm"
            onClick={() => openWindow({ kind: "settings", path: "/settings/accounts" })}
          >
            <UserIcon className="size-3.5" aria-hidden="true" />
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
