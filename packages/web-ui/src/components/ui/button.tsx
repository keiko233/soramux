import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "cn";
import { Slot } from "radix-ui";

const buttonVariants = cva(
  "group/button inline-flex shrink-0 items-center justify-center gap-1 border-0 bg-clip-padding text-xs leading-none font-medium whitespace-nowrap transition-colors duration-100 outline-none select-none focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-45 aria-invalid:ring-2 aria-invalid:ring-destructive/30 [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-3.5",
  {
    variants: {
      variant: {
        default: "bg-s3 text-foreground hover:bg-s4",
        primary: "bg-ac text-ac-ink hover:bg-ac-hi",
        outline: "bg-s3 text-foreground hover:bg-s4",
        secondary: "bg-s2 text-foreground hover:bg-s3",
        ghost: "bg-transparent text-tx2 hover:bg-s3 hover:text-foreground",
        destructive: "bg-s3 text-err hover:bg-s4",
        link: "bg-transparent text-foreground underline-offset-4 hover:underline",
      },
      size: {
        default:
          "h-6 px-2 text-xs has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3.5",
        xs: "h-5 px-1.5 text-[11px] [&_svg:not([class*='size-'])]:size-3",
        sm: "h-6 px-2 text-xs [&_svg:not([class*='size-'])]:size-3.5",
        lg: "h-7 gap-2 px-3 text-[13px] has-data-[icon=inline-end]:pr-2.5 has-data-[icon=inline-start]:pl-2.5 [&_svg:not([class*='size-'])]:size-4",
        icon: "size-6 [&_svg:not([class*='size-'])]:size-3.5",
        "icon-xs": "size-5 [&_svg:not([class*='size-'])]:size-3",
        "icon-sm": "size-6 [&_svg:not([class*='size-'])]:size-3.5",
        "icon-lg": "size-7 [&_svg:not([class*='size-'])]:size-4",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

function Button({
  className,
  variant = "default",
  size = "default",
  asChild = false,
  ...props
}: React.ComponentProps<"button"> &
  VariantProps<typeof buttonVariants> & {
    asChild?: boolean;
  }) {
  const Comp = asChild ? Slot.Root : "button";

  return (
    <Comp
      data-slot="button"
      data-variant={variant}
      data-size={size}
      className={cn(buttonVariants({ variant, size, className }))}
      {...props}
    />
  );
}

export { Button, buttonVariants };
