// SPDX-License-Identifier: AGPL-3.0-or-later

import type {
  InputHTMLAttributes,
  ReactNode,
  SelectHTMLAttributes,
  TextareaHTMLAttributes,
} from "react";
import { cn } from "./cn";

const CONTROL_CLASS =
  "w-full rounded-md border border-border bg-surface-base px-2 py-1.5 text-xs text-text-primary placeholder:text-text-muted focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring disabled:opacity-50";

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
      <label htmlFor={htmlFor} className="block text-xs font-medium text-text-secondary">
        {label}
      </label>
      {children}
      {hint && !error ? <p className="text-[10px] text-text-muted">{hint}</p> : null}
      {error ? <p className="text-[10px] text-status-failed">{error}</p> : null}
    </div>
  );
}

export function TextInput({ className, ...props }: InputHTMLAttributes<HTMLInputElement>) {
  return <input className={cn(CONTROL_CLASS, className)} {...props} />;
}

export function TextArea({ className, ...props }: TextareaHTMLAttributes<HTMLTextAreaElement>) {
  return <textarea className={cn(CONTROL_CLASS, "min-h-20 resize-y", className)} {...props} />;
}

export function NativeSelect({ className, ...props }: SelectHTMLAttributes<HTMLSelectElement>) {
  return <select className={cn(CONTROL_CLASS, className)} {...props} />;
}

export interface CheckboxRowProps extends InputHTMLAttributes<HTMLInputElement> {
  readonly label: string;
}

export function CheckboxRow({ label, className, id, ...props }: CheckboxRowProps) {
  return (
    <label
      htmlFor={id}
      className={cn("flex items-center gap-2 text-xs text-text-secondary", className)}
    >
      <input
        id={id}
        type="checkbox"
        className="size-3.5 accent-accent focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-focus-ring"
        {...props}
      />
      {label}
    </label>
  );
}
