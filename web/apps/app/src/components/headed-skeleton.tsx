import { SkeletonRows } from "#/components/ui/skeleton";

interface HeadedSkeletonProps {
  rows: number;
}

/** A table's frame while it loads: its 32px header row, then `rows` skeleton rows. */
export function HeadedSkeleton({ rows }: HeadedSkeletonProps) {
  return (
    <div aria-hidden="true">
      <div className="h-8" />
      <SkeletonRows rows={rows} />
    </div>
  );
}
