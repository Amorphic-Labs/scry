import { cn } from "cn";
import type { ComponentProps } from "react";

type CheckboxProps = Omit<ComponentProps<"input">, "type">;

/**
 * The app's checkbox (web/DESIGN.md "Controls"): a native input in a 16px glyph box, square at the
 * small control radius, a 1px border on `line-3` (3:1 on the ground), cobalt only when checked (a white tick),
 * and a visible focus ring. Name it with `aria-label` or a wrapping `<label>`.
 */
export function Checkbox({ className, ...props }: CheckboxProps) {
  return (
    <input
      type="checkbox"
      data-slot="checkbox"
      className={cn(
        "grid size-3.5 shrink-0 appearance-none place-items-center rounded-sm border border-line-3 bg-transparent checked:border-cobalt checked:bg-cobalt checked:after:h-1 checked:after:w-1.75 checked:after:-translate-y-px checked:after:-rotate-45 checked:after:border-b-[1.5px] checked:after:border-l-[1.5px] checked:after:border-white focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring disabled:opacity-60",
        className,
      )}
      {...props}
    />
  );
}
