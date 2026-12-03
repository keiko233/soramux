// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMemo } from "react";
import Gauge from "~icons/solar/pie-chart-2-linear";
import { useSession, useTranscript } from "../../../../api/sessions";
import { EmptyState } from "../../../../components/ui/empty-state";
import { Progress } from "../../../../components/ui/progress";
import { m } from "../../../../paraglide/messages.js";
import { getActiveLocale, useLocale } from "../../../../platform/locale";
import { extractLatestTokenUsage } from "./git-diff-parser";

export function ContextPanel({ sessionId }: { readonly sessionId: string }) {
  useLocale();
  const session = useSession(sessionId);
  const transcript = useTranscript(sessionId);

  const usage = useMemo(
    () => extractLatestTokenUsage(transcript.data?.updates ?? []),
    [transcript.data?.updates],
  );

  const percent =
    usage !== undefined && usage.size > 0
      ? Math.min(100, Math.max(0, Math.round((usage.used / usage.size) * 100)))
      : undefined;
  const locale = getActiveLocale();
  const formatCount = (count: number) => count.toLocaleString(locale);

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
      {usage !== undefined ? (
        <div className="flex flex-col gap-2.5 rounded-xl border border-border bg-card p-3.5">
          <div className="flex items-baseline gap-2">
            <span className="text-xl font-medium tracking-tight text-foreground">
              {formatCount(usage.used)}
            </span>
            <span className="text-xs text-muted-foreground">
              {usage.size > 0
                ? `${m.inspector_context_tokens_of({ size: formatCount(usage.size) })}${percent === undefined ? "" : ` · ${percent}%`}`
                : m.inspector_context_tokens_used()}
            </span>
          </div>
          {percent !== undefined ? (
            <Progress
              value={percent}
              aria-label={m.inspector_context_usage_aria()}
              className="h-2 bg-muted"
            />
          ) : null}
          {usage.costUsd !== undefined ? (
            <p className="font-mono text-[11px] text-muted-foreground">
              {m.inspector_context_cost({ cost: usage.costUsd.toFixed(4) })}
            </p>
          ) : null}
        </div>
      ) : null}

      <EmptyState
        icon={<Gauge className="size-5" />}
        title={m.inspector_context_coming_title()}
        description={
          session.data?.modelId
            ? m.inspector_context_coming_description_model({ model: session.data.modelId })
            : m.inspector_context_coming_description()
        }
      />
    </div>
  );
}
