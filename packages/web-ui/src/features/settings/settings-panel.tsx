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

export function SettingsSectionLabel({
  children,
  className,
}: {
  readonly children: ReactNode;
  readonly className?: string;
}) {
  return (
    <p
      className={cn(
        "text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase",
        className,
      )}
    >
      {children}
    </p>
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

export function SettingsTableHead({
  className,
  children,
}: {
  readonly className?: string;
  readonly children: ReactNode;
}) {
  return (
    <div
      role="row"
      className={cn(
        "grid min-h-8 items-center gap-3 bg-s2 px-4 text-[11px] leading-4 font-semibold tracking-[0.06em] text-tx3 uppercase",
        className,
      )}
    >
      {children}
    </div>
  );
}

export function SettingsTableRow({
  className,
  children,
}: {
  readonly className?: string;
  readonly children: ReactNode;
}) {
  return (
    <div
      role="row"
      className={cn(
        "grid min-h-12 items-center gap-3 border-t border-background px-4 py-2 text-[13px] leading-5",
        className,
      )}
    >
      {children}
    </div>
  );
}

type StatusTone = "ok" | "warn" | "err" | "idle" | "info";

const STATUS_TEXT_CLASS: Record<StatusTone, string> = {
  ok: "text-ok",
  warn: "text-warn",
  err: "text-err",
  idle: "text-tx2",
  info: "text-foreground",
};

const STATUS_DOT_CLASS: Record<StatusTone, string> = {
  ok: "bg-ok",
  warn: "bg-warn",
  err: "bg-err",
  idle: "bg-idle",
  info: "bg-ac",
};

export function StatusPill({
  tone,
  children,
  className,
}: {
  readonly tone: StatusTone;
  readonly children: ReactNode;
  readonly className?: string;
}) {
  return (
    <span
      className={cn(
        "inline-flex h-5 items-center gap-2 text-[12px] leading-none font-medium whitespace-nowrap",
        STATUS_TEXT_CLASS[tone],
        className,
      )}
    >
      <span className={cn("size-1.5 shrink-0", STATUS_DOT_CLASS[tone])} aria-hidden="true" />
      {children}
    </span>
  );
}
