// SPDX-License-Identifier: AGPL-3.0-or-later

import { Gauge } from "lucide-react";
import { useMemo } from "react";
import { useSession, useTranscript } from "../../../../api/sessions";
import { EmptyState } from "../../../../components/ui/empty-state";
import { Progress } from "../../../../components/ui/progress";
import { extractLatestTokenUsage, formatTokenCount } from "./git-diff-parser";

export function ContextPanel({ sessionId }: { readonly sessionId: string }) {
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

  return (
    <div className="flex min-h-0 flex-1 flex-col gap-4 overflow-y-auto p-4">
      {usage !== undefined ? (
        <div className="flex flex-col gap-2.5 rounded-xl border border-border bg-card p-3.5">
          <div className="flex items-baseline gap-2">
            <span className="text-2xl font-medium tracking-tight text-foreground">
              {formatTokenCount(usage.used)}
            </span>
            <span className="text-xs text-muted-foreground">
              {usage.size > 0
                ? `of ${formatTokenCount(usage.size)} tokens${percent === undefined ? "" : ` · ${percent}%`}`
                : "tokens used"}
            </span>
          </div>
          {percent !== undefined ? (
            <Progress value={percent} aria-label="Context token usage" className="h-2 bg-muted" />
          ) : null}
          {usage.costUsd !== undefined ? (
            <p className="font-mono text-[11px] text-muted-foreground">
              Estimated cost: ${usage.costUsd.toFixed(4)}
            </p>
          ) : null}
        </div>
      ) : null}

      <EmptyState
        icon={<Gauge className="size-4" />}
        title="Context viewer coming soon"
        description={
          session.data?.modelId
            ? `Detailed token breakdown and files-in-context for ${session.data.modelId} will appear here.`
            : "Detailed token breakdown and files-in-context inspection will appear here."
        }
      />
    </div>
  );
}
