import * as React from "react";
import { cva } from "class-variance-authority";
import type { VariantProps } from "class-variance-authority";
import { cn } from "cn";

// Full width inside a panel, set off by a hairline from what is above it, text at the 20px edge.
const alertVariants = cva(
  "group/alert relative grid w-full gap-0.5 border-line px-5 py-3 text-left text-xs text-foreground not-first:border-t has-[>svg]:grid-cols-[auto_1fr] has-[>svg]:gap-x-2.5 *:[svg]:row-span-2 *:[svg]:translate-y-0.5 *:[svg:not([class*='size-'])]:size-3.5",
  {
    variants: {
      variant: {
        neutral: "bg-muted *:[svg]:text-muted-foreground",
        // Only the icon takes the status color: amber text on its tint misses 4.5:1.
        warning: "bg-warning-tint *:[svg]:text-warning",
        critical: "bg-critical-tint *:[svg]:text-critical",
      },
    },
    defaultVariants: {
      variant: "neutral",
    },
  },
);

interface AlertProps extends React.ComponentProps<"div">, VariantProps<typeof alertVariants> {}

function Alert({ className, variant, ...props }: AlertProps) {
  return (
    <div
      data-slot="alert"
      role="alert"
      className={cn(alertVariants({ variant }), className)}
      {...props}
    />
  );
}

function AlertDescription({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      data-slot="alert-description"
      className={cn(
        "text-xs text-pretty text-fg-1 [&_a]:underline [&_a]:underline-offset-3 [&_a]:hover:text-foreground [&_p:not(:last-child)]:mb-4",
        className,
      )}
      {...props}
    />
  );
}

export { Alert, AlertDescription };
