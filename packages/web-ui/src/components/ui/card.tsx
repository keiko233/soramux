// SPDX-License-Identifier: AGPL-3.0-or-later

import type { HTMLAttributes } from "react";
import { cn } from "./cn";

export function Card({ className, ...props }: HTMLAttributes<HTMLElement>) {
  return (
    <section
      className={cn("rounded-lg border border-border bg-surface-raised", className)}
      {...props}
    />
  );
}
