import { Skeleton } from "#/components/ui/skeleton";
import { gridClasses } from "./small-multiples";

interface SmallMultiplesSkeletonProps {
  count: number;
}

/** Reserve each plot, its dates and the second line that narrow panels need for the total. */
export function SmallMultiplesSkeleton({ count }: SmallMultiplesSkeletonProps) {
  return (
    <div aria-hidden="true" className={gridClasses(count)}>
      {Array.from({ length: count }, (_, index) => (
        <div key={index} className="@container min-w-0">
          <Skeleton shape="plot" className="h-32 @min-[12rem]:h-27" />
        </div>
      ))}
    </div>
  );
}
