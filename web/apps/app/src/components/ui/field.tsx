"use client";

import { cn } from "cn";

/** The message under an invalid control, announced as it appears. */
export function FieldError({ className, ...props }: React.ComponentProps<"div">) {
  return (
    <div
      role="alert"
      data-slot="field-error"
      className={cn("text-xs font-normal text-critical", className)}
      {...props}
    />
  );
}
