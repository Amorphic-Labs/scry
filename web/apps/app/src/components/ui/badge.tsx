import { mergeProps } from "@base-ui/react/merge-props";
import { useRender } from "@base-ui/react/use-render";
import { cva } from "class-variance-authority";
import type { VariantProps } from "class-variance-authority";
import { cn } from "cn";
import GaugeIcon from "lucide-react/icons/gauge";

// Warning and critical tint their background; a count sits on bg-3 in tabular figures.
const badgeVariants = cva(
  "group/badge inline-flex w-fit shrink-0 items-center justify-center gap-1 overflow-hidden rounded-sm text-2xs font-medium whitespace-nowrap focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring [&>svg]:pointer-events-none [&>svg]:size-3!",
  {
    variants: {
      variant: {
        neutral: "h-4.5 bg-muted px-1.5 text-fg-1 ring-1 ring-line ring-inset",
        warning: "h-4.5 bg-warning-tint px-1.5 text-warning",
        critical: "h-4.5 bg-critical-tint px-1.5 text-critical",
        slow: "h-4 bg-warning-tint px-1 text-warning",
        count: "h-4 min-w-4 bg-bg-3 px-1 text-fg-1 tabular-nums",
      },
      // `sm` is a tag in a dense row, such as a timeline step's.
      size: { default: "", sm: "h-4 px-1 text-3xs/3.5" },
    },
    defaultVariants: {
      variant: "neutral",
      size: "default",
    },
  },
);

interface BadgeProps extends useRender.ComponentProps<"span">, VariantProps<typeof badgeVariants> {}

/**
 * A short tag. A `slow` tag carries its gauge itself, since its meaning never changes; a warning or
 * critical tag takes its icon from the caller, as its meaning does.
 */
function Badge({
  className,
  variant = "neutral",
  size = "default",
  render,
  children,
  ...props
}: BadgeProps) {
  return useRender({
    defaultTagName: "span",
    props: mergeProps<"span">(
      {
        className: cn(badgeVariants({ variant, size }), className),
        children:
          variant === "slow" ? (
            <>
              <GaugeIcon aria-hidden="true" />
              {children}
            </>
          ) : (
            children
          ),
      },
      props,
    ),
    render,
    state: {
      slot: "badge",
      variant,
    },
  });
}

export { Badge };
