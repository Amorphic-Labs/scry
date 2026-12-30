import * as React from "react";
import { cn } from "cn";

function Label({ className, htmlFor, ...props }: React.ComponentProps<"label">) {
  return (
    <label
      data-slot="label"
      htmlFor={htmlFor}
      className={cn(
        "flex items-center gap-2 text-xs font-medium text-muted-foreground select-none group-data-[disabled=true]:pointer-events-none group-data-[disabled=true]:text-fg-3 peer-disabled:cursor-not-allowed peer-disabled:text-fg-3",
        className,
      )}
      {...props}
    />
  );
}

export { Label };
