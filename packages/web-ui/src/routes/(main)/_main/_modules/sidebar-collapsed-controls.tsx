// SPDX-License-Identifier: AGPL-3.0-or-later

import PanelLeft from "~icons/solar/panel-left-linear";
import SquarePen from "~icons/solar/pen-new-square-linear";
import { Button } from "../../../../components/ui/button";
import { Kbd } from "../../../../components/ui/kbd";
import { Tooltip, TooltipContent, TooltipTrigger } from "../../../../components/ui/tooltip";
import { m } from "../../../../paraglide/messages.js";

/**
 * Header controls shown only while the sidebar is collapsed: the sidebar
 * re-open button and a new-session button. The sidebar itself renders nothing
 * when collapsed, so these are the mouse entry points back into it.
 */
export function SidebarCollapsedControls({
  onToggleSidebar,
  onNewSession,
}: {
  readonly onToggleSidebar: () => void;
  readonly onNewSession: (projectId?: string) => void;
}) {
  return (
    <>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.session_open_projects_sidebar()}
            onClick={onToggleSidebar}
            className="shrink-0 text-tx2 hover:bg-s3 hover:text-tx"
          >
            <PanelLeft className="size-4" aria-hidden="true" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {m.session_projects_tooltip()} <Kbd>⌘B</Kbd>
        </TooltipContent>
      </Tooltip>
      <Tooltip>
        <TooltipTrigger asChild>
          <Button
            variant="ghost"
            size="icon-sm"
            aria-label={m.session_new()}
            onClick={() => onNewSession()}
            className="shrink-0 text-tx2 hover:bg-s3 hover:text-tx"
          >
            <SquarePen className="size-4" aria-hidden="true" />
          </Button>
        </TooltipTrigger>
        <TooltipContent>
          {m.session_new()} <Kbd>⌘N</Kbd>
        </TooltipContent>
      </Tooltip>
      <span className="h-[18px] w-px shrink-0 self-center bg-background" aria-hidden="true" />
    </>
  );
}
