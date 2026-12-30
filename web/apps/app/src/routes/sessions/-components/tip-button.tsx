import type { ComponentProps } from "react";
import { Button } from "#/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";

/**
 * An icon button named by its `label`, which the shared tooltip shows on hover and focus
 * (web/DESIGN.md "Hover cards") in place of a native `title`.
 */
export function TipButton({
  label,
  ...props
}: Omit<ComponentProps<typeof Button>, "aria-label" | "title"> & { label: string }) {
  return (
    <Tooltip>
      <TooltipTrigger
        render={<Button variant="ghost" size="icon" aria-label={label} {...props} />}
      />
      <TooltipContent>{label}</TooltipContent>
    </Tooltip>
  );
}
