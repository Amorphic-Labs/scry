import { SkeletonRows } from "#/components/ui/skeleton";

/**
 * A table while it loads, at its loaded size: the header row, then `rows` 32px rows.
 */
export function TableSkeleton({ rows }: { rows: number }) {
  return (
    <>
      <div aria-hidden="true" className="head-rule h-8" />
      <SkeletonRows rows={rows} />
    </>
  );
}
