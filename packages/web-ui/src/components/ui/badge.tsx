import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "cn";
import { Slot } from "radix-ui";

const badgeVariants = cva(
  "group/badge inline-flex h-4 min-w-4 w-fit shrink-0 items-center justify-center gap-1 overflow-hidden border-0 px-1 py-0 text-[11px] leading-none font-medium tabular-nums whitespace-nowrap transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 aria-invalid:ring-2 aria-invalid:ring-destructive/30 [&>svg]:pointer-events-none [&>svg]:size-2.5!",
  {
    variants: {
      variant: {
        default: "bg-s4 text-foreground [a]:hover:bg-s4/80",
        secondary: "bg-s3 text-foreground [a]:hover:bg-s3/80",
        destructive: "bg-s3 text-destructive [a]:hover:bg-s4",
        outline: "bg-transparent px-0 text-tx2 [a]:hover:text-foreground",
        ghost: "bg-transparent text-tx2 hover:bg-s3 hover:text-foreground",
        link: "bg-transparent px-0 text-foreground underline-offset-4 hover:underline",
        muted: "bg-s3 text-tx2",
        warning: "bg-s3 text-warning",
        success: "bg-s3 text-success",
        info: "bg-s3 text-status-completed",
        ac: "bg-ac text-ac-ink",
      },
    },
    defaultVariants: {
      variant: "default",
    },
  },
);

function Badge({
  className,
  variant = "default",
  asChild = false,
  ...props
}: React.ComponentProps<"span"> & VariantProps<typeof badgeVariants> & { asChild?: boolean }) {
  const Comp = asChild ? Slot.Root : "span";

  return (
    <Comp
      data-slot="badge"
      data-variant={variant}
      className={cn(badgeVariants({ variant }), className)}
      {...props}
    />
  );
}

export { Badge, badgeVariants };
