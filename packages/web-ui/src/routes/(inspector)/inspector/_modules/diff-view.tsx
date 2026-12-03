// SPDX-License-Identifier: AGPL-3.0-or-later

import { cn } from "../../../../components/ui/cn";
import type { DiffRow } from "./git-diff-parser";

const ROW_STYLES: Record<DiffRow["kind"], string> = {
  hunk: "bg-s2 text-tx3",
  added: "bg-diff-added-bg text-diff-added",
  removed: "bg-diff-removed-bg text-diff-removed",
  meta: "text-tx3",
  context: "text-tx2",
};

export function DiffCode({
  rows,
  className,
}: {
  readonly rows: readonly DiffRow[];
  readonly className?: string;
}) {
  return (
    <div className={cn("overflow-x-auto bg-s1 font-mono text-xs leading-5", className)}>
      <div className="min-w-max">
        {rows.map((row, index) => (
          <div
            key={`${row.kind}-${index}`}
            className={cn("flex min-h-5 whitespace-pre", ROW_STYLES[row.kind])}
          >
            <span className="w-10 shrink-0 pr-3 text-right text-tx3 tabular-nums select-none">
              {row.number ?? ""}
            </span>
            <code className="pr-4 font-mono">{row.text.length > 0 ? row.text : " "}</code>
          </div>
        ))}
      </div>
    </div>
  );
}
