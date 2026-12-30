import { useNavigate } from "@tanstack/react-router";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import {
  DEFAULT_SPEND_BASIS,
  SPEND_BASES,
  SPEND_BASIS_DESCRIPTIONS,
  SPEND_BASIS_LONG_NAMES,
  SPEND_BASIS_NAMES,
  useSpendBasis,
} from "#/lib/billing";

/**
 * The top bar's one cost basis, which every money figure, chart, ranking and table follows: a
 * button named for the basis whose menu explains each.
 */
export function BasisPicker() {
  const basis = useSpendBasis();
  const navigate = useNavigate();
  return (
    <DropdownMenu>
      <DropdownMenuTrigger
        render={
          <Button aria-label={`Cost basis: ${SPEND_BASIS_NAMES[basis]}`}>
            {SPEND_BASIS_NAMES[basis]}
            {/* A phone's bar holds a page's own actions too, so the button keeps only its name. */}
            <ChevronDownIcon aria-hidden="true" className="max-sm:hidden" />
          </Button>
        }
      />
      <DropdownMenuContent positionMethod="fixed" align="end" className="w-72">
        <DropdownMenuGroup>
          <DropdownMenuLabel>Show costs as</DropdownMenuLabel>
          <DropdownMenuRadioGroup
            value={basis}
            onValueChange={(value) => {
              const next = SPEND_BASES.find((candidate) => candidate === value);
              if (next === undefined) return;
              // A failed navigation renders in the route's error component.
              void navigate({
                to: ".",
                search: (prev) => ({
                  ...prev,
                  basis: next === DEFAULT_SPEND_BASIS ? undefined : next,
                }),
              });
            }}
          >
            {SPEND_BASES.map((option) => (
              <DropdownMenuRadioItem key={option} value={option} closeOnClick>
                <span className="flex flex-col gap-0.5 py-1.5">
                  {SPEND_BASIS_LONG_NAMES[option]}
                  <span className="text-xs text-muted-foreground">
                    {SPEND_BASIS_DESCRIPTIONS[option]}
                  </span>
                </span>
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
        </DropdownMenuGroup>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
