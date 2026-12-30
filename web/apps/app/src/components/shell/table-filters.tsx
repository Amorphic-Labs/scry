import ListFilterIcon from "lucide-react/icons/list-filter";
import type { ComponentProps, Ref } from "react";
import { Button } from "#/components/ui/button";
import { FacetRail } from "#/components/ui/facet-rail";
import { Popover, PopoverContent, PopoverTrigger } from "#/components/ui/popover";
import { useIsBelow } from "#/lib/breakpoints";
import { SidebarFacets } from "./sidebar-facets";

interface TableFiltersProps extends ComponentProps<typeof FacetRail> {
  /** Observe the facets themselves, which a narrow screen hides behind the trigger. */
  ref?: Ref<HTMLElement>;
  label: string;
  onClearAll: () => void;
}

/** The page keeps its filter controls when the sidebar becomes a navigation sheet. */
export function TableFilters({ ref, label, onClearAll, ...facets }: TableFiltersProps) {
  const isNarrow = useIsBelow("lg");
  const selected = facets.groups.flatMap((group) =>
    group.values.filter((value) => value.isSelected),
  );
  const filters = (
    <section ref={ref} aria-label={label} className="flex flex-col">
      <FacetRail {...facets} />
    </section>
  );
  const clear = selected.length > 0 && (
    <Button
      variant="ghost"
      className="lg:mx-3 lg:mt-2"
      aria-label={`Clear filters: ${selected.map((value) => value.label).join(", ")}`}
      onClick={onClearAll}
    >
      {isNarrow ? "Clear" : `Clear filters (${String(selected.length)})`}
    </Button>
  );
  // Keep desktop actions in the rail so changing a filter never moves the page's figures.
  if (!isNarrow) {
    return (
      <SidebarFacets>
        {filters}
        {clear}
      </SidebarFacets>
    );
  }
  return (
    <>
      <Popover>
        <PopoverTrigger render={<Button variant="menu" aria-label={label} />}>
          <ListFilterIcon aria-hidden="true" />
          Filter{selected.length > 0 && ` (${String(selected.length)})`}
        </PopoverTrigger>
        <PopoverContent variant="list" align="end">
          {filters}
        </PopoverContent>
      </Popover>
      {clear}
    </>
  );
}
