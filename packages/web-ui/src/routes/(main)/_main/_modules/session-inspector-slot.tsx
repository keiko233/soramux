// SPDX-License-Identifier: AGPL-3.0-or-later

import { PanelRight } from "lucide-react";
import { EmptyState } from "../../../../components/ui/empty-state";

export function SessionInspectorSlot({ sessionId }: { readonly sessionId: string }) {
  return (
    <aside
      aria-label="Session inspector"
      data-session-id={sessionId}
      className="hidden w-[400px] shrink-0 flex-col border-l border-border bg-sidebar lg:flex"
    >
      <div className="flex h-14 shrink-0 items-center border-b border-border px-4">
        <span className="text-[13px] font-medium text-muted-foreground">Inspector</span>
      </div>
      <div className="flex min-h-0 flex-1 items-center justify-center p-4">
        <EmptyState
          icon={<PanelRight className="size-4" />}
          title="Inspector coming soon"
          description="Changes, context, terminal, and files for this session will appear here."
          className="w-full"
        />
      </div>
    </aside>
  );
}
