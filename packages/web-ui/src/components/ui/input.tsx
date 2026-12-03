import * as React from "react";
import { cn } from "cn";

function Input({ className, type, ...props }: React.ComponentProps<"input">) {
  return (
    <input
      type={type}
      data-slot="input"
      className={cn(
        "h-7 w-full min-w-0 border-0 bg-s2 px-2 py-0 text-[13px] leading-5 transition-colors outline-none file:inline-flex file:h-6 file:border-0 file:bg-transparent file:text-xs file:font-medium file:text-foreground placeholder:text-tx3 focus-visible:bg-s3 focus-visible:shadow-[inset_0_-2px_0_var(--ac)] focus-visible:outline-none disabled:pointer-events-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:shadow-[inset_0_-2px_0_var(--err)]",
        className,
      )}
      {...props}
    />
  );
}

export { Input };
