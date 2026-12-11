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
import UserIcon from "~icons/solar/user-linear";
import {
  useAccounts,
  useQuotaSnapshots,
  useRefreshAllQuotas,
  useRefreshQuota,
  useUsageSummary,
} from "../../../../api/accounts";
import { describeConnectError } from "../../../../api/errors";
import {
  useAccountFailoverPolicies,
  useSetAccountFailoverPolicy,
} from "../../../../api/multi-repo-and-failover";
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
import {
  promoteFallbackProfile,
  resolveEffectiveFailoverPolicy,
} from "../../../../features/inspector/project-actions-bar";
import { m } from "../../../../paraglide/messages.js";
import { useLocale } from "../../../../platform/locale";
import { useWindowHost } from "../../../../platform/window-host-provider";
import {
  nextProbeCountdownMinutes,
  quotaCooldownRemainingMs,
  quotaSourceKind,
  formatSubscriptionTier,
  quotaSourceLabel,
  quotaWindowIsExpired,
} from "./quota-format";

type QuotaMeterTone = "ok" | "warn" | "err";

const QUOTA_VALUE_TEXT: Record<QuotaMeterTone, string> = {
  ok: "text-tx",
  warn: "text-warning",
  err: "text-err",
};

const PROVIDER_ORDER: readonly AgentProvider[] = [
  AgentProvider.CLAUDE_CODE,
  AgentProvider.CODEX,
  AgentProvider.ANTIGRAVITY,
  AgentProvider.OPENCODE,
  AgentProvider.CURSOR,
  AgentProvider.CUSTOM,
  AgentProvider.UNSPECIFIED,
];

const THRESHOLD_PRESETS: readonly number[] = [0, 85, 90, 95, 98];

function canonicalProviderScope(provider: AgentProvider, account?: AccountProfile): string {
  const fromAccount = account?.providerId.trim() ?? "";
  if (fromAccount.length > 0) {
    return fromAccount;
  }
  switch (provider) {
    case AgentProvider.CLAUDE_CODE:
      return "claude_code";
    case AgentProvider.CODEX:
      return "codex";
    case AgentProvider.ANTIGRAVITY:
      return "antigravity";
    case AgentProvider.OPENCODE:
      return "opencode";
    case AgentProvider.CURSOR:
      return "cursor";
    default:
      return "*";
  }
}

function providerScopeDisplayLabel(scope: string): string {
  if (scope === "*") {
    return m.spec04_failover_global_default();
  }
  switch (scope) {
    case "claude_code":
      return "Claude Code";
    case "codex":
      return "Codex";
    case "antigravity":
      return "Antigravity";
    case "opencode":
      return "OpenCode";
    case "cursor":
      return "Cursor";
    default:
      return scope.replace(/^registry:|^custom:/, "");
  }
}

/** Drops spend/credit pseudo-windows the CLI reports alongside real rate-limit windows. */
function isRateWindow(window: QuotaWindow): boolean {
  return !/spend|credit/i.test(window.windowName);
}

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

function quotaWindowLabel(rawName: string): string {
  const separator = rawName.indexOf(":");
  if (separator > 0) {
    const group = rawName.slice(separator + 1).trim();
    const base = quotaWindowLabel(rawName.slice(0, separator));
    return group.length > 0 ? `${group} · ${base}` : base;
  }
  const name = rawName;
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
    <div className="flex min-w-0 flex-col gap-1">
      <div className="flex items-baseline justify-between gap-2 text-[11px]">
        <span className="truncate text-tx2">{label}</span>
        {expired ? null : (
          <span className={cn("font-medium tabular-nums", QUOTA_VALUE_TEXT[tone])}>
            {used.toFixed(0)}%
          </span>
        )}
      </div>
      <Progress
        value={expired ? 0 : used}
        tone={expired ? "default" : tone}
        aria-label={m.quota_window_usage_aria({ label })}
        className="h-1 bg-s3"
      />
      <span className="min-h-[15px] truncate text-[10px] text-tx3">
        {window.resetsAtUnixMs <= 0n
          ? ""
          : expired
            ? m.quota_reset_refresh()
            : m.quota_resets({ time: resetLabel(window.resetsAtUnixMs, nowMs, format) })}
      </span>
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
  const windows = (snapshot?.windows ?? []).filter(isRateWindow);
  const cooldownMs = snapshot === undefined ? 0 : quotaCooldownRemainingMs(snapshot, nowMs);
  const cooldown = cooldownMs > 0 ? nextProbeCountdownMinutes(cooldownMs) : undefined;
  const source = snapshot === undefined ? undefined : quotaSourceState(snapshot);
  const tier = formatSubscriptionTier(account.status?.subscriptionTier ?? "");
  return (
    <div className="flex flex-col gap-2 bg-s1 px-3 py-2.5">
      <div className="flex items-center gap-2.5">
        <AgentLogo
          providerId={account.providerId}
          provider={account.provider}
          className="size-4 shrink-0"
        />
        <span className="min-w-0 truncate text-sm font-medium text-tx">{account.name}</span>
        {tier.length > 0 ? (
          <Badge variant="ac" className="h-5 shrink-0 px-1.5">
            {tier}
          </Badge>
        ) : null}
        {active ? (
          <span className="shrink-0 text-[11px] font-medium text-success">{m.quota_in_use()}</span>
        ) : null}
        {source === undefined ? null : (
          <span className={cn("shrink-0 text-[11px]", source.className)}>{source.label}</span>
        )}
        <span className="flex-1" />
        <span className="shrink-0 text-[10px] text-tx3">
          {lastUpdatedLabel(snapshot?.fetchedUnixMs ?? 0n, nowMs)}
          {cooldown === undefined ? null : ` · ${m.quota_cooldown({ minutes: cooldown })}`}
        </span>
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

      {windows.length > 0 ? (
        <div
          className={cn(
            "grid gap-x-4 gap-y-2",
            windows.length === 4 ? "grid-cols-2" : "grid-cols-[repeat(auto-fit,minmax(150px,1fr))]",
          )}
        >
          {windows.map((window, index) => (
            <QuotaMeter
              key={`${account.profileId}-${window.windowName}-${index}`}
              window={window}
              nowMs={nowMs}
              format={format}
            />
          ))}
        </div>
      ) : (
        <div className="flex items-center gap-3">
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
  const failoverPolicies = useAccountFailoverPolicies(open);
  const saveFailoverPolicy = useSetAccountFailoverPolicy();
  const locale = useLocale();
  const [selectedScope, setSelectedScope] = useState<string>("*");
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

  const groups = useMemo(() => {
    const snapshotByProfile = new Map(
      (snapshots.data?.snapshots ?? []).map((snapshot) => [snapshot.profileId, snapshot]),
    );
    const all = accounts.data?.accounts ?? [];
    return PROVIDER_ORDER.map((provider) => {
      const rows = all
        .filter((account) =>
          provider === AgentProvider.UNSPECIFIED
            ? !PROVIDER_ORDER.includes(account.provider) ||
              account.provider === AgentProvider.UNSPECIFIED
            : account.provider === provider,
        )
        .map((account) => ({ account, snapshot: snapshotByProfile.get(account.profileId) }));
      const activeId =
        rows.find((row) => row.snapshot?.rateLimited !== true)?.account.profileId ??
        rows[0]?.account.profileId;
      return { provider, rows, activeId };
    }).filter((group) => group.rows.length > 0);
  }, [accounts.data?.accounts, snapshots.data?.snapshots]);

  const availableScopes = useMemo(() => {
    const scopes: string[] = ["*"];
    for (const group of groups) {
      const id = canonicalProviderScope(group.provider, group.rows[0]?.account);
      if (id !== "*" && !scopes.includes(id)) {
        scopes.push(id);
      }
    }
    return scopes;
  }, [groups]);

  const activeScope = availableScopes.includes(selectedScope) ? selectedScope : "*";

  const scopeAccounts = useMemo(() => {
    if (activeScope === "*") {
      return [];
    }
    return (accounts.data?.accounts ?? []).filter(
      (account) =>
        account.enabled && canonicalProviderScope(account.provider, account) === activeScope,
    );
  }, [accounts.data?.accounts, activeScope]);

  const effectivePolicy = useMemo(
    () => resolveEffectiveFailoverPolicy(failoverPolicies.data?.policies ?? [], activeScope),
    [failoverPolicies.data?.policies, activeScope],
  );

  const orderedFallbackAccounts = useMemo(() => {
    if (scopeAccounts.length <= 1) {
      return [];
    }
    const rank = new Map(
      effectivePolicy.fallbackProfileIds.map((profileId, idx) => [profileId, idx]),
    );
    return [...scopeAccounts].sort((left, right) => {
      const leftRank = rank.get(left.profileId) ?? Number.MAX_SAFE_INTEGER;
      const rightRank = rank.get(right.profileId) ?? Number.MAX_SAFE_INTEGER;
      return leftRank - rightRank;
    });
  }, [effectivePolicy.fallbackProfileIds, scopeAccounts]);

  const persistPolicy = (patch: {
    readonly autoSwitchOnRateLimit?: boolean;
    readonly autoResumeOnReset?: boolean;
    readonly proactiveThresholdPercent?: number;
    readonly fallbackProfileIds?: readonly string[];
  }) => {
    const defaultOrder = orderedFallbackAccounts.map((acct) => acct.profileId);
    const fallbackIds =
      patch.fallbackProfileIds ??
      (effectivePolicy.fallbackProfileIds.length > 0
        ? effectivePolicy.fallbackProfileIds
        : defaultOrder);
    void saveFailoverPolicy
      .mutateAsync({
        providerId: activeScope,
        autoSwitchOnRateLimit: patch.autoSwitchOnRateLimit ?? effectivePolicy.autoSwitchOnRateLimit,
        autoResumeOnReset: patch.autoResumeOnReset ?? effectivePolicy.autoResumeOnReset,
        proactiveThresholdPercent:
          patch.proactiveThresholdPercent ?? effectivePolicy.proactiveThresholdPercent,
        fallbackProfileIds: [...fallbackIds],
      })
      .catch(() => undefined);
  };

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent showCloseButton={false} className="max-h-[90vh] gap-0 p-0 sm:max-w-[680px]">
        <DialogHeader className="gap-1 px-6 pt-5 pb-3">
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

        <div className="flex max-h-[min(420px,50vh)] flex-col gap-2 overflow-y-auto px-6 pb-3">
          {accounts.isPending || snapshots.isPending ? (
            <p className="px-1 py-3 text-xs text-tx3">{m.quota_loading()}</p>
          ) : null}
          {accounts.isError || snapshots.isError ? (
            <p className="px-1 py-3 text-xs text-err">
              {describeConnectError(accounts.error ?? snapshots.error)}
            </p>
          ) : null}
          {!accounts.isPending && !snapshots.isPending && groups.length === 0 ? (
            <p className="bg-s1 px-3 py-6 text-center text-xs text-tx3">{m.quota_no_accounts()}</p>
          ) : null}
          {groups.flatMap((group) =>
            group.rows.map(({ account, snapshot }) => (
              <AccountQuotaCard
                key={account.profileId}
                account={account}
                snapshot={snapshot}
                active={group.activeId === account.profileId && group.rows.length > 1}
                nowMs={nowMs}
                format={format}
              />
            )),
          )}
        </div>

        <div className="flex flex-col gap-2.5 border-t border-background px-6 py-3">
          <div className="flex flex-wrap items-center justify-between gap-2">
            <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
              {m.spec04_failover_heading()}
            </span>
            <div
              className="flex flex-wrap items-center gap-1"
              aria-label={m.spec04_failover_provider_label()}
            >
              {availableScopes.map((scope) => (
                <Button
                  key={scope}
                  variant={scope === activeScope ? "primary" : "secondary"}
                  size="xs"
                  onClick={() => {
                    setSelectedScope(scope);
                  }}
                >
                  {providerScopeDisplayLabel(scope)}
                </Button>
              ))}
            </div>
          </div>

          <div className="flex items-center gap-3">
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="text-[13px] font-medium text-tx">{m.quota_auto_switch()}</span>
              <span className="text-xs text-tx3">{m.quota_auto_switch_description()}</span>
            </div>
            <Switch
              checked={effectivePolicy.autoSwitchOnRateLimit}
              disabled={saveFailoverPolicy.isPending}
              onCheckedChange={(checked) => {
                persistPolicy({ autoSwitchOnRateLimit: checked });
              }}
              aria-label={m.quota_auto_switch()}
            />
          </div>

          <div className="flex items-center gap-3">
            <div className="flex min-w-0 flex-1 flex-col gap-0.5">
              <span className="text-[13px] font-medium text-tx">
                {m.spec04_failover_auto_resume()}
              </span>
              <span className="text-xs text-tx3">{m.spec04_failover_auto_resume_desc()}</span>
            </div>
            <Switch
              checked={effectivePolicy.autoResumeOnReset}
              disabled={saveFailoverPolicy.isPending}
              onCheckedChange={(checked) => {
                persistPolicy({ autoResumeOnReset: checked });
              }}
              aria-label={m.spec04_failover_auto_resume()}
            />
          </div>

          <div className="flex flex-wrap items-center justify-between gap-2 pt-0.5">
            <span className="text-xs text-tx2">{m.spec04_failover_threshold()}</span>
            <div className="flex items-center gap-1">
              {THRESHOLD_PRESETS.map((preset) => {
                const selected = Math.round(effectivePolicy.proactiveThresholdPercent) === preset;
                return (
                  <Button
                    key={preset}
                    variant={selected ? "primary" : "secondary"}
                    size="xs"
                    disabled={saveFailoverPolicy.isPending}
                    onClick={() => {
                      persistPolicy({ proactiveThresholdPercent: preset });
                    }}
                  >
                    {preset === 0 ? m.spec04_failover_threshold_hard_only() : `${preset}%`}
                  </Button>
                );
              })}
            </div>
          </div>

          {activeScope === "*" ? null : (
            <div className="flex flex-col gap-1.5 pt-0.5">
              <span className="text-xs text-tx2">{m.spec04_failover_fallbacks()}</span>
              {orderedFallbackAccounts.length > 0 ? (
                <div className="flex flex-wrap items-center gap-1.5">
                  {orderedFallbackAccounts.map((acct, index) => (
                    <button
                      key={acct.profileId}
                      type="button"
                      disabled={saveFailoverPolicy.isPending || index === 0}
                      title={m.spec04_failover_promote({ name: acct.name })}
                      aria-label={m.spec04_failover_promote({ name: acct.name })}
                      onClick={() => {
                        const currentIds = orderedFallbackAccounts.map((item) => item.profileId);
                        const nextOrder = promoteFallbackProfile(currentIds, acct.profileId);
                        persistPolicy({ fallbackProfileIds: nextOrder });
                      }}
                      className={cn(
                        "inline-flex items-center gap-1.5 bg-s1 px-2 py-1 text-xs text-tx transition-colors",
                        index === 0 ? "cursor-default" : "hover:bg-s2",
                      )}
                    >
                      <Badge variant={index === 0 ? "ac" : "muted"}>#{index + 1}</Badge>
                      <span className="truncate font-medium">{acct.name}</span>
                      {index > 0 ? <span className="text-[10px] text-tx3">↑</span> : null}
                    </button>
                  ))}
                </div>
              ) : (
                <p className="text-xs text-tx3">{m.spec04_failover_no_fallbacks()}</p>
              )}
            </div>
          )}
        </div>

        {refreshAll.error || saveFailoverPolicy.error ? (
          <p className="px-6 pt-2 text-xs text-err">
            {describeConnectError(refreshAll.error ?? saveFailoverPolicy.error)}
          </p>
        ) : null}

        <DialogFooter className="items-center justify-between px-6 py-3">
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
