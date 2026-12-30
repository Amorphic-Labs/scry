import { Button as ButtonPrimitive } from "@base-ui/react/button";
import { cva } from "class-variance-authority";
import type { VariantProps } from "class-variance-authority";
import { cn } from "cn";

import { Spinner } from "./spinner";

// Press feedback is shared with toggles and other compact controls.
// The ::after is the hit area: 24px at least (WCAG 2.5.8), 44px under a coarse pointer, centred and
// invisible, so a small button looks as it did.
// Disabled styles key on `data-disabled`, which Base UI sets with `focusableWhenDisabled` too.
const buttonClasses = cva(
  "group/button relative inline-flex shrink-0 pressable items-center justify-center rounded-md border border-transparent bg-clip-padding text-xs font-medium whitespace-nowrap select-none after:absolute after:top-1/2 after:left-1/2 after:size-full after:min-h-6 after:min-w-6 after:-translate-1/2 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring aria-invalid:border-critical pointer-coarse:after:min-h-11 pointer-coarse:after:min-w-11 data-disabled:pointer-events-none not-aria-busy:data-disabled:text-fg-3 [&_svg]:pointer-events-none [&_svg]:shrink-0 not-aria-busy:data-disabled:[&_svg]:text-fg-3 [&_svg:not([class*='size-'])]:size-3.75 aria-busy:[&>[data-icon=inline-start]]:hidden",
  {
    variants: {
      variant: {
        default:
          "border-input bg-card text-foreground hover:bg-accent aria-expanded:bg-active [&_svg]:text-muted-foreground",
        primary:
          "bg-cobalt text-white hover:bg-[color-mix(in_srgb,var(--cobalt)_88%,white)] not-aria-busy:data-disabled:bg-muted [&_svg]:text-white",
        secondary:
          "bg-muted text-fg-1 hover:bg-active hover:text-foreground aria-expanded:bg-active aria-expanded:text-foreground",
        ghost:
          "text-fg-1 hover:bg-accent hover:text-foreground in-data-[slot=popover-content]:hover:bg-pop-hover aria-expanded:bg-active aria-expanded:text-foreground",
        // A section title row's menu, such as "Group by Project ▾" or "Duration ▾" (web/DESIGN.md
        // "Controls"): the label quiet, a chosen value in `text-foreground`. Borderless, so its glyphs
        // sit on the edge with `-ml-2.5` at the default size.
        menu: "border-0 font-normal text-muted-foreground hover:bg-accent hover:text-foreground aria-expanded:bg-active aria-expanded:text-foreground [&_svg]:text-fg-3",
        danger:
          "text-critical hover:bg-critical-tint aria-expanded:bg-critical-tint [&_svg]:text-critical",
        // Over content, such as "Jump to live" at a feed's foot.
        floating:
          "border-input bg-card text-foreground shadow-md hover:bg-accent [&_svg]:text-muted-foreground",
      },
      size: {
        default:
          "h-7 gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
        xs: "h-5 gap-1 rounded-sm px-1.5 text-2xs [&_svg:not([class*='size-'])]:size-3",
        sm: "h-6 gap-1 px-2 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5",
        lg: "h-8 gap-1.5 px-3 has-data-[icon=inline-end]:pr-2.5 has-data-[icon=inline-start]:pl-2.5 [&_svg:not([class*='size-'])]:size-4",
        "page-name": "h-7 min-w-0 gap-1.5 px-1 text-base font-semibold",
        "time-range": "h-7 min-w-11 gap-1.5 px-2.5 max-[360px]:gap-1 max-[360px]:px-1.5",
        icon: "size-7",
        search: "size-7 gap-1.5 min-[1360px]:w-56 min-[1360px]:justify-start min-[1360px]:px-2.5",
        // Default on a tablet or desktop; under 640px only its icon shows, its label `max-sm:sr-only`.
        "icon-phone":
          "h-7 gap-1.5 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2 max-sm:w-7 max-sm:gap-0 max-sm:px-0 max-sm:has-data-[icon=inline-start]:pl-0",
        // A mark on a track, such as a commit on the session timeline's Git lane.
        "icon-2xs": "size-4.5 rounded-sm [&_svg:not([class*='size-'])]:size-3.5",
        "icon-xs": "size-5 rounded-sm [&_svg:not([class*='size-'])]:size-3",
        "icon-sm": "size-6",
        "icon-lg": "size-8 [&_svg:not([class*='size-'])]:size-4",
      },
    },
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

/**
 * A button's classes for an element that isn't a `Button` (a link, a span), merged so a variant's
 * border colour wins over the base's transparent one.
 */
function buttonVariants(options?: Parameters<typeof buttonClasses>[0]): string {
  return cn(buttonClasses(options));
}

interface ButtonProps extends ButtonPrimitive.Props, VariantProps<typeof buttonClasses> {
  /**
   * Shows a spinner before the label, which stays, and disables the button. The spinner takes the
   * place of a leading icon (`data-icon="inline-start"`), so a button with one keeps its width.
   */
  loading?: boolean;
}

function Button({
  className,
  variant = "default",
  size = "default",
  loading = false,
  disabled,
  children,
  ...props
}: ButtonProps) {
  return (
    <ButtonPrimitive
      data-slot="button"
      data-variant={variant}
      data-size={size}
      className={buttonVariants({ variant, size, className })}
      disabled={disabled === true || loading}
      aria-busy={loading || undefined}
      {...props}
    >
      {loading ? (
        <>
          <Spinner aria-hidden="true" className="size-3.5" />
          {children}
        </>
      ) : (
        children
      )}
    </ButtonPrimitive>
  );
}

export { Button, buttonVariants };
