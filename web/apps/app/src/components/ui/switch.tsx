"use client";

import { Switch as SwitchPrimitive } from "@base-ui/react/switch";
import { cn } from "cn";

interface SwitchProps extends SwitchPrimitive.Root.Props {
  size?: "sm" | "default";
}

function Switch({ className, size = "default", ...props }: SwitchProps) {
  return (
    <SwitchPrimitive.Root
      data-slot="switch"
      data-size={size}
      className={cn(
        // The app's control language (web/DESIGN.md "Controls"): square at the 4px control radius,
        // a 1px border on the input token, cobalt only when on, a visible focus ring.
        "peer group/switch relative inline-flex shrink-0 items-center rounded-sm border border-input p-px transition-colors duration-100 after:absolute after:-inset-x-3 after:-inset-y-2 focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring aria-invalid:border-critical data-[size=default]:h-4 data-[size=default]:w-7 data-[size=sm]:h-3.5 data-[size=sm]:w-6 data-checked:border-cobalt data-checked:bg-cobalt data-unchecked:bg-transparent data-disabled:cursor-not-allowed data-disabled:opacity-60 data-disabled:data-checked:border-fg-3 data-disabled:data-checked:bg-fg-3",
        className,
      )}
      {...props}
    >
      <SwitchPrimitive.Thumb
        data-slot="switch-thumb"
        className="pointer-events-none block rounded-[2px] bg-fg-3 transition-transform duration-100 ease-out group-data-[size=default]/switch:size-3 group-data-[size=sm]/switch:size-2.5 motion-reduce:transition-none data-checked:bg-white group-data-[size=default]/switch:data-checked:translate-x-3 group-data-[size=sm]/switch:data-checked:translate-x-2.5"
      />
    </SwitchPrimitive.Root>
  );
}

export { Switch };
