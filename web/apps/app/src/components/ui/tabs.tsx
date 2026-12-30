"use client";

import { Tabs as TabsPrimitive } from "@base-ui/react/tabs";
import { cva } from "class-variance-authority";
import { cn } from "cn";

interface TabsProps extends TabsPrimitive.Root.Props {
  /**
   * Flush joins an editor's toolbar and result pane without space between their borders;
   * `sections` lays the list and its panels out as sections on 1px seams (`section-gap`).
   */
  spacing?: "default" | "flush" | "page" | "sections";
}

const SPACING = {
  default: "gap-2",
  flush: "gap-0",
  page: "gap-4",
  sections: "section-gap gap-px",
} as const;

function Tabs({ className, spacing = "default", ...props }: TabsProps) {
  return (
    <TabsPrimitive.Root
      data-slot="tabs"
      className={cn("group/tabs flex data-horizontal:flex-col", SPACING[spacing], className)}
      {...props}
    />
  );
}

// The selected tab is underlined in fg-0.
const tabsListVariants = cva(
  "group/tabs-list inline-flex w-fit items-center gap-0.5 text-muted-foreground group-data-horizontal/tabs:h-10 group-data-vertical/tabs:h-fit group-data-vertical/tabs:flex-col group-data-vertical/tabs:items-stretch group-data-horizontal/tabs:in-[.section-head]:h-11",
);

function TabsList({ className, ...props }: TabsPrimitive.List.Props) {
  return (
    <TabsPrimitive.List
      data-slot="tabs-list"
      className={cn(tabsListVariants(), className)}
      {...props}
    />
  );
}

function TabsTrigger({ className, ...props }: TabsPrimitive.Tab.Props) {
  return (
    <TabsPrimitive.Tab
      data-slot="tabs-trigger"
      className={cn(
        "relative inline-flex h-full items-center justify-center gap-1.5 px-2 text-sm whitespace-nowrap text-muted-foreground group-data-vertical/tabs:h-8 group-data-vertical/tabs:justify-start hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring disabled:pointer-events-none disabled:text-fg-3 has-data-[icon=inline-end]:pr-1.5 has-data-[icon=inline-start]:pl-1.5 aria-disabled:pointer-events-none aria-disabled:text-fg-3 data-active:font-medium data-active:text-foreground [&_svg]:pointer-events-none [&_svg]:shrink-0 [&_svg:not([class*='size-'])]:size-3.75",
        "after:absolute after:rounded-t-xs after:bg-foreground after:opacity-0 group-data-horizontal/tabs:after:inset-x-2 group-data-horizontal/tabs:after:bottom-0 group-data-horizontal/tabs:after:h-0.5 group-data-vertical/tabs:after:inset-y-1 group-data-vertical/tabs:after:right-0 group-data-vertical/tabs:after:w-0.5 data-active:after:opacity-100",
        className,
      )}
      {...props}
    />
  );
}

interface TabsContentProps extends TabsPrimitive.Panel.Props {
  /** `focus` draws the focus frame over the panel's content (`focus-frame`), for a panel that fills its pane. */
  frame?: "none" | "focus";
}

function TabsContent({ className, frame = "none", ...props }: TabsContentProps) {
  return (
    <TabsPrimitive.Panel
      data-slot="tabs-content"
      // A leaving panel hides at once, so two panels never share a frame and shift the page.
      className={cn(
        "flex-1 text-sm outline-none data-ending-style:hidden",
        frame === "focus" && "focus-frame",
        className,
      )}
      {...props}
    />
  );
}

export { Tabs, TabsList, TabsTrigger, TabsContent };
