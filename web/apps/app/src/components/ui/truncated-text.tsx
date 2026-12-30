import { cn } from "cn";
import type { ComponentProps, ReactNode } from "react";
import { InlineTip } from "./inline-tip";
import { ROW_LINK } from "./table";

interface TruncatedTextProps {
  /** The text, cut short with an ellipsis where its box ends. */
  children: ReactNode;
  /** What the tip shows in place of the whole text, such as a model's full id; it then always opens. */
  tip?: ReactNode;
  /** The element that holds the text, such as a row's link; a span when omitted. */
  render?: ComponentProps<typeof InlineTip>["children"];
  /**
   * `row-link` makes it its row's stretched link (`ROW_LINK`). Its type and colour come from
   * `className`: it has none of its own, so lint allows them (`vite.config.ts`).
   */
  variant?: "default" | "row-link";
  className?: string;
}

/**
 * Text cut short with an ellipsis whose whole text, or `tip`, shows in the shared tooltip on hover
 * or keyboard focus, and on a touch screen after a long press (web/DESIGN.md "Hover cards"), only when the text is cut or a `tip` is given;
 * the app's one replacement for a native `title`. A click on it still reaches its row.
 */
export function TruncatedText({
  children,
  tip,
  render,
  variant = "default",
  className,
}: TruncatedTextProps) {
  const element: ComponentProps<typeof InlineTip>["children"] = render ?? <span />;
  const { type: Element, props: own } = element;
  return (
    <InlineTip tip={tip}>
      <Element
        {...own}
        // Positioned, so its clip also holds screen-reader text laid out past its end.
        className={cn(
          "relative block min-w-0 truncate",
          own.className,
          variant === "row-link" && ROW_LINK,
          className,
        )}
      >
        {children}
      </Element>
    </InlineTip>
  );
}
