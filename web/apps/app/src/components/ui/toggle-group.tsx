import * as React from "react";
import { Toggle as TogglePrimitive } from "@base-ui/react/toggle";
import { ToggleGroup as ToggleGroupPrimitive } from "@base-ui/react/toggle-group";
import type { VariantProps } from "class-variance-authority";
import { cn } from "cn";

import { toggleVariants } from "./toggle";

/** What a group hands its items: the look every item takes unless the group leaves it unset. */
interface ToggleGroupContextValue extends VariantProps<typeof toggleVariants> {
  spacing: number;
}

const ToggleGroupContext = React.createContext<ToggleGroupContextValue | null>(null);

function useToggleGroup(): ToggleGroupContextValue {
  const context = React.useContext(ToggleGroupContext);
  if (context === null) throw new Error("cannot render a ToggleGroupItem outside a ToggleGroup");
  return context;
}

interface GapStyle extends React.CSSProperties {
  "--gap": number;
}

interface ToggleGroupProps
  extends Omit<ToggleGroupPrimitive.Props, "style">, VariantProps<typeof toggleVariants> {
  spacing?: number;
  /** Inline styles, merged under the gap the group sets from `spacing`. */
  style?: React.CSSProperties;
}

function ToggleGroup({
  className,
  variant,
  size,
  spacing = 2,
  style,
  children,
  ...props
}: ToggleGroupProps) {
  const gapStyle: GapStyle = { ...style, "--gap": spacing };
  return (
    <ToggleGroupPrimitive
      data-slot="toggle-group"
      data-variant={variant}
      data-size={size}
      data-spacing={spacing}
      style={gapStyle}
      className={cn(
        "group/toggle-group flex w-fit flex-row items-center gap-[--spacing(var(--gap))] rounded-md data-[variant=segmented]:gap-0.5 data-[variant=segmented]:bg-muted data-[variant=segmented]:p-0.5 data-vertical:flex-col data-vertical:items-stretch",
        className,
      )}
      {...props}
    >
      {/* oxlint-disable-next-line react/jsx-no-constructed-context-values -- React Compiler memoizes this object */}
      <ToggleGroupContext value={{ variant, size, spacing }}>{children}</ToggleGroupContext>
    </ToggleGroupPrimitive>
  );
}

interface ToggleGroupItemProps extends TogglePrimitive.Props, VariantProps<typeof toggleVariants> {}

function ToggleGroupItem({
  className,
  children,
  variant = "default",
  size = "default",
  ...props
}: ToggleGroupItemProps) {
  const context = useToggleGroup();

  return (
    <TogglePrimitive
      data-slot="toggle-group-item"
      data-variant={context.variant ?? variant}
      data-size={context.size ?? size}
      data-spacing={context.spacing}
      className={cn(
        "shrink-0 group-data-[spacing=0]/toggle-group:rounded-none group-data-[spacing=0]/toggle-group:px-2 focus:z-10 focus-visible:z-10 group-data-[spacing=0]/toggle-group:has-data-[icon=inline-end]:pr-1.5 group-data-[spacing=0]/toggle-group:has-data-[icon=inline-start]:pl-1.5 group-data-horizontal/toggle-group:data-[spacing=0]:first:rounded-l-md group-data-vertical/toggle-group:data-[spacing=0]:first:rounded-t-md group-data-horizontal/toggle-group:data-[spacing=0]:last:rounded-r-md group-data-vertical/toggle-group:data-[spacing=0]:last:rounded-b-md group-data-horizontal/toggle-group:data-[spacing=0]:data-[variant=outline]:border-l-0 group-data-vertical/toggle-group:data-[spacing=0]:data-[variant=outline]:border-t-0 group-data-horizontal/toggle-group:data-[spacing=0]:data-[variant=outline]:first:border-l group-data-vertical/toggle-group:data-[spacing=0]:data-[variant=outline]:first:border-t",
        toggleVariants({
          variant: context.variant ?? variant,
          size: context.size ?? size,
        }),
        className,
      )}
      {...props}
    >
      {children}
    </TogglePrimitive>
  );
}

export { ToggleGroup, ToggleGroupItem };
