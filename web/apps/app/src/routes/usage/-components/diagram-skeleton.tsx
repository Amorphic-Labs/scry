import { Skeleton } from "#/components/ui/skeleton";

interface DiagramSkeletonProps {
  diagram: "flow" | "map";
}

/** The plot and, below FlowSankey's 480px threshold, its two-column key. */
export function DiagramSkeleton({ diagram }: DiagramSkeletonProps) {
  return (
    <div aria-hidden="true" className="@container/diagram px-5 py-(--section-head-gap)">
      {/* The map adds a 36px zoom row to a 264px plot, three quarters as tall on a phone. */}
      <Skeleton className={diagram === "flow" ? "h-75" : "h-58.5 sm:h-75"} shape="plot" />
      {diagram === "flow" && (
        <div className="mt-2 flex flex-col gap-1.5 @min-[480px]/diagram:hidden">
          {["Harness", "Token kind", "Billing"].map((column) => (
            <div key={column} className="grid grid-cols-2 gap-x-3 gap-y-0.5">
              <Skeleton className="col-span-2 my-0.5 h-3 w-16" />
              <Skeleton className="my-3 h-5" width="4/5" />
              <Skeleton className="my-3 h-5" width="2/3" />
              {column !== "Harness" && (
                <>
                  <Skeleton className="my-3 h-5" width="3/4" />
                  <Skeleton className="my-3 h-5" width="4/5" />
                </>
              )}
            </div>
          ))}
        </div>
      )}
    </div>
  );
}
