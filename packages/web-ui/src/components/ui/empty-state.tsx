// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ReactNode } from "react";
import InboxIcon from "~icons/solar/inbox-linear";
import { cn } from "./cn";

export interface EmptyStateProps {
  readonly title: string;
  readonly description?: string;
  readonly action?: ReactNode;
  readonly className?: string;
  readonly icon?: ReactNode;
}

export function EmptyState({ title, description, action, className, icon }: EmptyStateProps) {
  return (
    <div
      className={cn(
        "flex flex-col items-center justify-center gap-2 px-6 py-8 text-center",
        className,
      )}
    >
      <span className="mb-2 flex size-10 items-center justify-center bg-s3 text-tx2">
        {icon ?? <InboxIcon className="size-5" />}
      </span>
      <p className="text-sm leading-5 font-semibold text-foreground">{title}</p>
      {description ? (
        <p className="max-w-[340px] text-[13px] leading-5 text-tx3">{description}</p>
      ) : null}
      {action}
    </div>
  );
}
