// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ReactNode } from "react";
import { Card } from "../../components/ui/card";
import { cn } from "../../components/ui/cn";

export function SettingsCard({
  className,
  children,
}: {
  readonly className?: string;
  readonly children: ReactNode;
}) {
  return <Card className={cn("gap-0 overflow-hidden bg-s1 py-0", className)}>{children}</Card>;
}

export function SettingsCardHeader({
  title,
  description,
  action,
  className,
}: {
  readonly title: string;
  readonly description?: string;
  readonly action?: ReactNode;
  readonly className?: string;
}) {
  return (
    <div className={cn("flex items-start justify-between gap-3 bg-s2 px-4 py-3", className)}>
      <div className="flex min-w-0 flex-col gap-0.5">
        <h2 className="text-[14px] leading-5 font-semibold text-foreground">{title}</h2>
        {description !== undefined ? (
          <p className="text-[12px] leading-4 text-tx3">{description}</p>
        ) : null}
      </div>
      {action}
    </div>
  );
}
export function SettingsRow({
  label,
  children,
  className,
}: {
  readonly label: string;
  readonly children: ReactNode;
  readonly className?: string;
}) {
  return (
    <div
      className={cn(
        "grid min-h-12 grid-cols-[160px_minmax(0,1fr)] items-center gap-3 border-t border-background px-4 py-2.5 text-[13px] leading-5 first:border-t-0",
        className,
      )}
    >
      <span className="text-tx3">{label}</span>
      <div className="min-w-0">{children}</div>
    </div>
  );
}

export function SettingsToggleRow({
  title,
  description,
  children,
  className,
}: {
  readonly title: string;
  readonly description: string;
  readonly children: ReactNode;
  readonly className?: string;
}) {
  return (
    <div
      className={cn(
        "flex items-center gap-4 border-t border-background px-4 py-3.5 first:border-t-0",
        className,
      )}
    >
      <div className="flex min-w-0 flex-1 flex-col gap-0.5">
        <span className="text-[13px] leading-5 font-medium text-foreground">{title}</span>
        <span className="text-[12px] leading-4 text-tx3">{description}</span>
      </div>
      {children}
    </div>
  );
}
