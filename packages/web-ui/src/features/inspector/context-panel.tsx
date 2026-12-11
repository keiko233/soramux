// SPDX-License-Identifier: AGPL-3.0-or-later

import { useMemo } from "react";
import Gauge from "~icons/solar/pie-chart-2-linear";
import { useSession, useTranscript } from "../../api/sessions";
import { EmptyState } from "../../components/ui/empty-state";
import { m } from "../../paraglide/messages.js";
import { getActiveLocale, useLocale } from "../../platform/locale";
import { extractLatestTokenUsage, formatTokenCount } from "./git-diff-parser";
import { ProjectActionsBar } from "./project-actions-bar";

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
  const modelMeta = [
    session.data?.modelId,
    usage === undefined || usage.size === 0 ? undefined : formatTokenCount(usage.size),
  ]
    .filter((part): part is string => part !== undefined && part.length > 0)
    .join(" · ");

  return (
    <div className="flex h-full min-h-0 w-full flex-1 flex-col gap-4 overflow-y-auto p-4">
      <ProjectActionsBar sessionId={sessionId} />

      {usage !== undefined ? (
        <div className="flex flex-col gap-3 bg-card p-4">
          <div className="flex items-center justify-between gap-2">
            <span className="shrink-0 whitespace-nowrap text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
              {m.inspector_context_window()}
            </span>
            {modelMeta.length > 0 ? (
              <span className="min-w-0 truncate text-xs text-tx3" title={modelMeta}>
                {modelMeta}
              </span>
            ) : null}
          </div>
          <div className="flex flex-wrap items-baseline gap-2">
            <span className="text-[32px] leading-10 font-semibold tracking-tight text-foreground tabular-nums">
              {formatCount(usage.used)}
            </span>
            <span className="text-[13px] text-tx3 tabular-nums">
              {usage.size > 0
                ? `${m.inspector_context_tokens_of({ size: formatCount(usage.size) })}${percent === undefined ? "" : ` · ${percent}%`}`
                : m.inspector_context_tokens_used()}
            </span>
          </div>
          {percent !== undefined ? (
            <div
              role="progressbar"
              aria-label={m.inspector_context_usage_aria()}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={percent}
              className="h-2 w-full bg-s3"
            >
              <div className="h-full bg-ac" style={{ width: `${percent}%` }} />
            </div>
          ) : null}
          {usage.costUsd !== undefined ? (
            <>
              <div className="h-px bg-background" />
              <div className="flex items-center justify-between gap-2 text-xs">
                <span className="text-tx3">{m.inspector_context_cost_label()}</span>
                <span className="font-mono text-foreground tabular-nums">
                  ${usage.costUsd.toFixed(4)}
                </span>
              </div>
            </>
          ) : null}
        </div>
      ) : null}

      <div className="flex flex-col gap-1.5">
        <div className="flex items-center justify-between px-0.5">
          <span className="text-[11px] font-semibold tracking-[0.06em] text-tx3 uppercase">
            {m.inspector_context_files_heading()}
          </span>
        </div>
        <div className="bg-card">
          <EmptyState
            icon={<Gauge className="size-5" />}
            title={m.inspector_context_coming_title()}
            description={
              session.data?.modelId
                ? m.inspector_context_coming_description_model({ model: session.data.modelId })
                : m.inspector_context_coming_description()
            }
            className="py-8"
          />
        </div>
      </div>

      {usage !== undefined ? (
        <p className="text-xs leading-5 text-tx3">{m.inspector_context_usage_note()}</p>
      ) : null}
    </div>
  );
}
