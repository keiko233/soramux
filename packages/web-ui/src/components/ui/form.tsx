// SPDX-License-Identifier: AGPL-3.0-or-later

import type { ComponentProps, InputHTMLAttributes, ReactNode, SelectHTMLAttributes } from "react";
import { Input } from "./input";
import { Label } from "./label";
import { Textarea } from "./textarea";

export interface FieldProps {
  readonly label: string;
  readonly htmlFor: string;
  readonly error?: string | undefined;
  readonly hint?: string | undefined;
  readonly children: ReactNode;
}

export function Field({ label, htmlFor, error, hint, children }: FieldProps) {
  return (
    <div className="space-y-1">
      <Label htmlFor={htmlFor} className="text-xs text-tx2">
        {label}
      </Label>
      {children}
      {hint && !error ? <p className="text-[11px] leading-4 text-tx3">{hint}</p> : null}
      {error ? <p className="text-[11px] leading-4 text-destructive">{error}</p> : null}
    </div>
  );
}

export function TextInput({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <Input className={className} {...props} />;
}

export function TextArea({ className, ...props }: ComponentProps<typeof Textarea>) {
  return <Textarea className={className} {...props} />;
}

export function NativeSelect({ className, ...props }: SelectHTMLAttributes<HTMLSelectElement>) {
  return (
    <select
      className={[
        "flex h-7 w-full min-w-0 border-0 bg-s2 px-2 text-[13px] leading-5 text-foreground outline-none",
        "focus-visible:bg-s3 focus-visible:shadow-[inset_0_-2px_0_var(--ac)]",
        "disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50",
        className ?? "",
      ].join(" ")}
      {...props}
    />
  );
}
