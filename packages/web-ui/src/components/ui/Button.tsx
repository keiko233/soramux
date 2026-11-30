import type { ButtonHTMLAttributes } from "react";

export function Button({ type = "button", ...props }: ButtonHTMLAttributes<HTMLButtonElement>) {
  return (
    <button
      type={type}
      className="rounded-md border border-border px-2 py-1 text-xs text-text-secondary hover:text-text-primary"
      {...props}
    />
  );
}
