import { cn } from "cn";
import type { CSSProperties } from "react";

const SKELETON_CLASSES = "animate-pulse bg-bg-3 motion-reduce:animate-none";

// `plot` stands in for a chart's square plot area, `disc` for a round chart such as a sunburst.
const SHAPES = { default: "rounded-sm", plot: "rounded-none", disc: "rounded-full" } as const;

/**
 * A placeholder's width: a number of spacing steps, as `w-24` reads (`24`), or a fraction of its
 * container, as `w-2/5` reads (`"2/5"`). A list of placeholders that vary their widths passes them
 * here, so its class stays one static string.
 */
export type SkeletonWidth = number | `${number}/${number}`;

/** The width `w-(--skeleton-width)` reads. */
interface WidthStyle extends CSSProperties {
  "--skeleton-width": string;
}

function widthOf(width: SkeletonWidth): string {
  return typeof width === "number"
    ? `calc(var(--spacing) * ${String(width)})`
    : `calc(${width} * 100%)`;
}

interface SkeletonProps extends React.ComponentProps<"div"> {
  shape?: keyof typeof SHAPES;
  width?: SkeletonWidth;
}

function Skeleton({ className, shape = "default", width, style, ...props }: SkeletonProps) {
  const sized: WidthStyle | undefined =
    width === undefined ? undefined : { ...style, "--skeleton-width": widthOf(width) };
  return (
    <div
      data-slot="skeleton"
      className={cn(
        SKELETON_CLASSES,
        SHAPES[shape],
        width !== undefined && "w-(--skeleton-width)",
        className,
      )}
      style={sized ?? style}
      {...props}
    />
  );
}

/** A skeleton for phrasing content, such as a line of text, where a block `<div>` can't go. */
function InlineSkeleton({ className, ...props }: React.ComponentProps<"span">) {
  return (
    <span
      data-slot="skeleton"
      className={cn("inline-block align-middle", SKELETON_CLASSES, SHAPES.default, className)}
      {...props}
    />
  );
}

const ROW_WIDTHS = ["2/5", "1/3", "1/2", "1/4"] as const;

/**
 * Rows standing in for a list or table while it loads, at the loaded rows' size: 32px each with
 * the row rule, a text-height bar on the 20px content edge and a shorter one at the right.
 */
function SkeletonRows({ rows, className }: { rows: number; className?: string }) {
  return (
    <div aria-hidden="true" className={className}>
      {Array.from({ length: rows }, (_, index) => (
        <div key={index} className="row-rule flex h-8 items-center justify-between gap-6 px-5">
          <Skeleton className="h-3" width={ROW_WIDTHS[index % ROW_WIDTHS.length] ?? "2/5"} />
          <Skeleton className="h-3 w-12" />
        </div>
      ))}
    </div>
  );
}

export { InlineSkeleton, Skeleton, SkeletonRows };
