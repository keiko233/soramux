// SPDX-License-Identifier: AGPL-3.0-or-later

import { zodResolver } from "@hookform/resolvers/zod";
import { useEffect, useMemo, useState } from "react";
import { useForm } from "react-hook-form";
import { z } from "zod";
import {
  AgentProvider,
  type AccountProfile,
  type QuotaSnapshot,
  type QuotaWindow,
} from "@soramux/proto-ts";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  useAccounts,
  useCreateAccountProfile,
  useQuotaSnapshots,
  useRefreshQuota,
  useUsageSummary,
} from "../../api/accounts";
import { describeConnectError } from "../../api/errors";
import { Badge } from "../../components/ui/Badge";
import { Button } from "../../components/ui/Button";
import { Card } from "../../components/ui/Card";
import { Dialog } from "../../components/ui/Dialog";
import { EmptyState } from "../../components/ui/EmptyState";
import { Field, NativeSelect, TextArea, TextInput } from "../../components/ui/Form";
import { cn } from "../../components/ui/cn";

const PROVIDER_LABEL: Record<AgentProvider, string> = {
  [AgentProvider.UNSPECIFIED]: "Unknown",
  [AgentProvider.CLAUDE_CODE]: "Claude Code",
  [AgentProvider.CODEX]: "Codex",
  [AgentProvider.ANTIGRAVITY]: "Antigravity",
  [AgentProvider.OPENCODE]: "OpenCode",
  [AgentProvider.CURSOR]: "Cursor",
  [AgentProvider.CUSTOM]: "Custom",
};

const CREATE_PROVIDERS = [
  AgentProvider.CLAUDE_CODE,
  AgentProvider.CODEX,
  AgentProvider.ANTIGRAVITY,
  AgentProvider.OPENCODE,
  AgentProvider.CURSOR,
  AgentProvider.CUSTOM,
] as const;

const USAGE_RANGE_ANCHOR_MS = Date.now();

function percent(used: number): number {
  return Math.min(100, Math.max(0, used));
}

function quotaColor(used: number): string {
  if (used >= 90) {
    return "bg-status-failed";
  }
  if (used >= 75) {
    return "bg-status-rate-limited";
  }
  return "bg-status-running";
}

function countdown(resetsAtUnixMs: bigint, nowMs: number): string {
  const remaining = Number(resetsAtUnixMs) - nowMs;
  if (remaining <= 0) {
    return "resetting";
  }
  const totalSeconds = Math.floor(remaining / 1000);
  const hours = Math.floor(totalSeconds / 3600);
  const minutes = Math.floor((totalSeconds % 3600) / 60);
  const seconds = totalSeconds % 60;
  if (hours > 0) {
    return `${hours}h ${minutes}m`;
  }
  if (minutes > 0) {
    return `${minutes}m ${seconds}s`;
  }
  return `${seconds}s`;
}

function formatTokens(value: bigint): string {
  const million = 1_000_000n;
  const thousand = 1_000n;
  if (value >= million) {
    return `${(value / million).toString()}.${((value % million) / 100_000n).toString()}M`;
  }
  if (value >= thousand) {
    return `${(value / thousand).toString()}.${((value % thousand) / 100n).toString()}k`;
  }
  return value.toString();
}

function formatUsd(value: number): string {
  return `$${value.toFixed(value >= 1 ? 2 : 4)}`;
}

function QuotaBar({ window, nowMs }: { readonly window: QuotaWindow; readonly nowMs: number }) {
  const used = percent(window.usedPercent);
  return (
    <div className="space-y-1">
      <div className="flex items-center justify-between gap-2 text-[10px]">
        <span className="font-medium text-text-secondary">{window.windowName || "window"}</span>
        <span className="text-text-muted">
          {used.toFixed(0)}% · resets in {countdown(window.resetsAtUnixMs, nowMs)}
        </span>
      </div>
      <div
        className="h-1.5 overflow-hidden rounded-full bg-surface-overlay"
        role="progressbar"
        aria-label={`${window.windowName || "quota"} usage`}
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(used)}
      >
        <div
          className={cn("h-full rounded-full transition-[width]", quotaColor(used))}
          style={{ width: `${used}%` }}
        />
      </div>
    </div>
  );
}

function SnapshotCard({
  snapshot,
  account,
  nowMs,
}: {
  readonly snapshot: QuotaSnapshot;
  readonly account: AccountProfile | undefined;
  readonly nowMs: number;
}) {
  const refreshQuota = useRefreshQuota();

  const refresh = async () => {
    try {
      await refreshQuota.mutateAsync({ profileId: snapshot.profileId, force: true });
    } catch {
      // The mutation error is rendered below.
    }
  };

  const refreshError = refreshQuota.error;
  const isRateLimited =
    refreshError !== undefined && ConnectError.from(refreshError).code === Code.ResourceExhausted;

  return (
    <div className="rounded-md border border-border bg-surface-base p-3">
      <div className="mb-2 flex items-start justify-between gap-2">
        <div>
          <p className="text-xs font-medium text-text-primary">
            {account?.name ?? snapshot.profileId}
          </p>
          <p className="text-[10px] text-text-muted">
            {PROVIDER_LABEL[snapshot.provider]} · {snapshot.source || "cached"}
          </p>
        </div>
        <Button
          variant="ghost"
          size="sm"
          disabled={refreshQuota.isPending}
          onClick={() => void refresh()}
        >
          {refreshQuota.isPending ? "Refreshing…" : "Refresh"}
        </Button>
      </div>
      <div className="space-y-2">
        {snapshot.windows.map((window, index) => (
          <QuotaBar key={`${window.windowName}-${index}`} window={window} nowMs={nowMs} />
        ))}
        {snapshot.windows.length === 0 ? (
          <p className="text-[10px] text-text-muted">No quota windows reported.</p>
        ) : null}
      </div>
      {snapshot.rateLimited ? (
        <p className="mt-2 text-[10px] text-status-rate-limited">
          Provider rate limit active
          {snapshot.errorMessage.length > 0 ? `: ${snapshot.errorMessage}` : "."}
        </p>
      ) : null}
      {refreshError ? (
        <p className="mt-2 text-[10px] text-status-failed">
          {isRateLimited
            ? `Refresh is cooling down (60s floor / 429 backoff). ${describeConnectError(refreshError)}`
            : describeConnectError(refreshError)}
        </p>
      ) : null}
    </div>
  );
}

function UsageRow({
  label,
  fromUnixMs,
  toUnixMs,
}: {
  readonly label: string;
  readonly fromUnixMs: bigint;
  readonly toUnixMs: bigint;
}) {
  const summary = useUsageSummary(fromUnixMs, toUnixMs);
  const rows = summary.data?.rows ?? [];
  const totalTokens = rows.reduce(
    (sum, row) =>
      sum + row.inputTokens + row.outputTokens + row.cacheReadTokens + row.cacheWriteTokens,
    0n,
  );
  const rowCount = rows.length;

  return (
    <div className="flex items-center justify-between gap-2 rounded-md border border-border px-2 py-1.5">
      <span className="text-[10px] font-medium text-text-secondary">{label}</span>
      <span className="flex items-center gap-3 text-[10px] text-text-muted">
        <span>{summary.isPending ? "…" : `${formatTokens(totalTokens)} tokens`}</span>
        <span>{summary.isPending ? "…" : formatUsd(summary.data?.totalEstimatedApiUsd ?? 0)}</span>
        <span>{summary.isPending ? "…" : `${rowCount} models`}</span>
      </span>
    </div>
  );
}

const createProfileSchema = z.object({
  name: z.string().trim().min(1, "A profile name is required").max(80),
  provider: z.number().int().min(1, "Choose a provider"),
  extraEnv: z.string(),
});

type CreateProfileValues = z.infer<typeof createProfileSchema>;

function parseExtraEnv(raw: string): Record<string, string> {
  const env: Record<string, string> = {};
  for (const line of raw.split("\n")) {
    const trimmed = line.trim();
    if (trimmed.length === 0) {
      continue;
    }
    const separator = trimmed.indexOf("=");
    if (separator > 0) {
      env[trimmed.slice(0, separator).trim()] = trimmed.slice(separator + 1).trim();
    }
  }
  return env;
}

interface CreateAccountProfileDialogProps {
  readonly open: boolean;
  readonly onOpenChange: (open: boolean) => void;
  readonly onCreated: () => void;
}

function CreateAccountProfileDialog({
  open,
  onOpenChange,
  onCreated,
}: CreateAccountProfileDialogProps) {
  const createProfile = useCreateAccountProfile();
  const {
    register,
    handleSubmit,
    formState: { errors, isSubmitting },
  } = useForm<CreateProfileValues>({
    resolver: zodResolver(createProfileSchema),
    defaultValues: { name: "", provider: AgentProvider.CLAUDE_CODE, extraEnv: "" },
  });

  const submit = handleSubmit(async (values) => {
    try {
      await createProfile.mutateAsync({
        name: values.name.trim(),
        provider: values.provider,
        extraEnv: parseExtraEnv(values.extraEnv),
      });
      onCreated();
      onOpenChange(false);
    } catch {
      // The mutation error is rendered below.
    }
  });

  return (
    <Dialog
      open={open}
      onOpenChange={onOpenChange}
      title="Create Account Profile"
      description="Profiles isolate provider config and credentials per account."
    >
      <form className="space-y-3" onSubmit={(event) => void submit(event)}>
        <Field label="Profile name" htmlFor="profile-name" error={errors.name?.message}>
          <TextInput id="profile-name" placeholder="claude-work" {...register("name")} />
        </Field>
        <Field label="Provider" htmlFor="profile-provider">
          <NativeSelect id="profile-provider" {...register("provider", { valueAsNumber: true })}>
            {CREATE_PROVIDERS.map((provider) => (
              <option key={provider} value={provider}>
                {PROVIDER_LABEL[provider]}
              </option>
            ))}
          </NativeSelect>
        </Field>
        <Field
          label="Extra environment"
          htmlFor="profile-env"
          hint="Optional KEY=VALUE pairs, one per line"
        >
          <TextArea id="profile-env" placeholder="ANTHROPIC_BASE_URL=…" {...register("extraEnv")} />
        </Field>
        {createProfile.error ? (
          <p className="text-xs text-status-failed">{describeConnectError(createProfile.error)}</p>
        ) : null}
        <div className="flex justify-end gap-2 pt-1">
          <Button variant="ghost" onClick={() => onOpenChange(false)}>
            Cancel
          </Button>
          <Button variant="primary" type="submit" disabled={isSubmitting}>
            {isSubmitting ? "Creating…" : "Create Profile"}
          </Button>
        </div>
      </form>
    </Dialog>
  );
}

export function AccountQuotaCompact() {
  const snapshots = useQuotaSnapshots([]);
  const first = snapshots.data?.snapshots[0];
  const maxUsed = first?.windows.reduce((max, window) => Math.max(max, window.usedPercent), 0) ?? 0;

  if (snapshots.isPending) {
    return <span className="text-[10px] text-text-muted">Quota…</span>;
  }
  if (snapshots.isError) {
    return <span className="text-[10px] text-status-failed">Quota unavailable</span>;
  }
  if (first === undefined) {
    return <span className="text-[10px] text-text-muted">No quota data</span>;
  }

  return (
    <div className="w-40 min-w-0">
      <div className="flex items-center justify-between text-[10px]">
        <span className="truncate text-text-secondary">
          {first.windows[0]?.windowName || "Quota"}
        </span>
        <span className="text-text-muted">{percent(maxUsed).toFixed(0)}%</span>
      </div>
      <div
        className="mt-1 h-1 overflow-hidden rounded-full bg-surface-overlay"
        role="progressbar"
        aria-label="Account quota usage"
        aria-valuemin={0}
        aria-valuemax={100}
        aria-valuenow={Math.round(percent(maxUsed))}
      >
        <div
          className={cn("h-full rounded-full", quotaColor(maxUsed))}
          style={{ width: `${percent(maxUsed)}%` }}
        />
      </div>
    </div>
  );
}

export function AccountQuotaPanel() {
  const accountsQuery = useAccounts();
  const snapshotsQuery = useQuotaSnapshots([]);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [createOpen, setCreateOpen] = useState(false);

  useEffect(() => {
    const timer = setInterval(() => setNowMs(Date.now()), 15_000);
    return () => clearInterval(timer);
  }, []);

  const accountsById = useMemo(() => {
    const map = new Map<string, AccountProfile>();
    for (const account of accountsQuery.data?.accounts ?? []) {
      map.set(account.profileId, account);
    }
    return map;
  }, [accountsQuery.data?.accounts]);

  const ranges = useMemo(() => {
    const end = BigInt(USAGE_RANGE_ANCHOR_MS);
    const day = 24n * 60n * 60n * 1000n;
    return [
      { label: "24h", from: end - day, to: end },
      { label: "7d", from: end - 7n * day, to: end },
      { label: "30d", from: end - 30n * day, to: end },
    ];
  }, []);

  const snapshots = snapshotsQuery.data?.snapshots ?? [];
  const hasAccounts = (accountsQuery.data?.accounts.length ?? 0) > 0;

  return (
    <Card className="flex min-h-0 flex-col">
      <header className="flex items-center justify-between gap-2 border-b border-border px-3 py-2">
        <div className="flex items-center gap-2">
          <h2 className="text-xs font-semibold uppercase tracking-wide text-text-secondary">
            Account Quota
          </h2>
          <Badge tone={snapshots.some((snapshot) => snapshot.rateLimited) ? "warning" : "neutral"}>
            {snapshots.length}
          </Badge>
        </div>
        <Button variant="secondary" size="sm" onClick={() => setCreateOpen(true)}>
          New Profile
        </Button>
      </header>
      <div className="min-h-0 flex-1 space-y-2 overflow-auto p-2">
        {snapshotsQuery.isPending ? (
          <p className="px-2 py-3 text-xs text-text-muted">Loading quota…</p>
        ) : null}
        {snapshotsQuery.isError ? (
          <p className="px-2 py-3 text-xs text-status-failed">
            {describeConnectError(snapshotsQuery.error)}
          </p>
        ) : null}
        {!snapshotsQuery.isPending && !snapshotsQuery.isError && snapshots.length === 0 ? (
          <EmptyState
            title="No quota snapshots"
            description={
              hasAccounts
                ? "Quota probes appear after a session reports usage."
                : "Create an account profile to track provider quota."
            }
          />
        ) : null}
        {snapshots.map((snapshot) => (
          <SnapshotCard
            key={snapshot.profileId}
            snapshot={snapshot}
            account={accountsById.get(snapshot.profileId)}
            nowMs={nowMs}
          />
        ))}

        <div className="space-y-1.5 border-t border-border pt-2">
          <p className="px-1 text-[10px] font-semibold uppercase tracking-wide text-text-muted">
            Usage Summary
          </p>
          {ranges.map((range) => (
            <UsageRow
              key={range.label}
              label={range.label}
              fromUnixMs={range.from}
              toUnixMs={range.to}
            />
          ))}
        </div>
      </div>

      <CreateAccountProfileDialog
        key={createOpen ? "open" : "closed"}
        open={createOpen}
        onOpenChange={setCreateOpen}
        onCreated={() => {
          void accountsQuery.refetch();
          void snapshotsQuery.refetch();
        }}
      />
    </Card>
  );
}
