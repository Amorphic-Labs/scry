import { cva } from "class-variance-authority";

const toggleVariants = cva(
  "group/toggle inline-flex pressable items-center justify-center gap-1.5 text-xs whitespace-nowrap focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:text-fg-3 aria-invalid:border-critical forced-colors:aria-pressed:outline-1 forced-colors:aria-pressed:-outline-offset-1 forced-colors:aria-pressed:outline-solid [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-3.75",
  {
    variants: {
      variant: {
        default:
          "rounded-md bg-transparent font-medium text-fg-1 hover:bg-accent hover:text-foreground aria-pressed:bg-active aria-pressed:text-foreground",
        outline:
          "rounded-md border border-input bg-transparent font-medium text-fg-1 hover:bg-accent hover:text-foreground aria-pressed:bg-active aria-pressed:text-foreground",
        // The pressed segment takes the cobalt-tinted selected
        // ground in its well, flat, with no shadow or ring.
        segmented:
          "rounded-sm text-muted-foreground hover:text-foreground aria-pressed:bg-active aria-pressed:font-medium aria-pressed:text-foreground",
      },
      size: {
        default:
          "h-7 min-w-7 px-2 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5",
        // Keep the full touch target within the top bar, even on narrow phones.
        toolbar:
          "relative h-7 min-w-7 px-2 max-[360px]:px-1 pointer-coarse:min-w-11 pointer-coarse:after:absolute pointer-coarse:after:inset-x-0 pointer-coarse:after:-inset-y-2.5",
        sm: "h-6 min-w-6 px-2 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 [&_svg:not([class*='size-'])]:size-3",
        lg: "h-8 min-w-8 px-2.5 has-data-[icon=inline-end]:pr-2 has-data-[icon=inline-start]:pl-2",
      },
    },
    // A segment sits 2px inside its 28px track, so the default size is 24px tall.
    compoundVariants: [
      { variant: "segmented", size: ["default", "toolbar"], className: "h-6 min-w-6" },
    ],
    defaultVariants: {
      variant: "default",
      size: "default",
    },
  },
);

export { toggleVariants };
