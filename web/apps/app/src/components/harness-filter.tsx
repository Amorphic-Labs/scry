import ListFilterIcon from "lucide-react/icons/list-filter";
import PlusIcon from "lucide-react/icons/plus";
import { Button } from "./ui/button";
import { FilterChip } from "./ui/filter-chip";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSub,
  DropdownMenuSubContent,
  DropdownMenuSubTrigger,
  DropdownMenuTrigger,
} from "./ui/dropdown-menu";
import { HARNESSES, harnessName, isHarness } from "#/lib/harness";
import type { Harness } from "#/lib/harness";

interface HarnessFilterProps {
  value: Harness | undefined;
  onChange: (value: Harness | undefined) => void;
  /**
   * How the unset filter draws: `token` a quiet "+ Filter" ending a row of query tokens, as on
   * Latency; `toolbar` an outlined "Filter" button in a page's toolbar, as on Tools.
   */
  trigger?: "token" | "toolbar";
}

/** The common metric dimension supported by every Latency and Tools read. */
export function HarnessFilter({ value, onChange, trigger = "token" }: HarnessFilterProps) {
  const choices = (
    <DropdownMenuRadioGroup
      value={value ?? ""}
      onValueChange={(next) => {
        if (typeof next === "string" && isHarness(next)) onChange(next);
      }}
    >
      {HARNESSES.map((harness) => (
        <DropdownMenuRadioItem key={harness} value={harness}>
          {harnessName(harness)}
        </DropdownMenuRadioItem>
      ))}
    </DropdownMenuRadioGroup>
  );
  if (value !== undefined)
    return (
      <FilterChip field="Harness" value={harnessName(value)} onRemove={() => onChange(undefined)}>
        {choices}
      </FilterChip>
    );
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button
            variant={trigger === "token" ? "menu" : "default"}
            size={trigger === "token" ? "sm" : "default"}
            aria-label="Add filter"
          />
        }
      >
        {trigger === "token" ? (
          <PlusIcon aria-hidden="true" />
        ) : (
          <ListFilterIcon aria-hidden="true" />
        )}
        Filter
      </DropdownMenuTrigger>
      <DropdownMenuContent>
        <DropdownMenuSub>
          <DropdownMenuSubTrigger>Harness</DropdownMenuSubTrigger>
          <DropdownMenuSubContent>{choices}</DropdownMenuSubContent>
        </DropdownMenuSub>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
