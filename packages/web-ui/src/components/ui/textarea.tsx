import * as React from "react";
import { cn } from "cn";

function Textarea({ className, ...props }: React.ComponentProps<"textarea">) {
  return (
    <textarea
      data-slot="textarea"
      className={cn(
        "flex field-sizing-content min-h-16 w-full resize-none border-0 bg-s2 px-2 py-2 text-[13px] leading-5 transition-colors outline-none placeholder:text-tx3 focus-visible:bg-s3 focus-visible:shadow-[inset_0_-2px_0_var(--ac)] focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-50 aria-invalid:shadow-[inset_0_-2px_0_var(--err)]",
        className,
      )}
      {...props}
    />
  );
}

export { Textarea };
