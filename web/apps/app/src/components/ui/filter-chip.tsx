import { cn } from "cn";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import XIcon from "lucide-react/icons/x";
import type { ReactNode } from "react";
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "./dropdown-menu";

interface FilterChipProps {
  /** The field it filters, such as "Model". */
  field: string;
  /** The chosen value, or null while the filter is unset. */
  value: string | null;
  /** Clears the filter; the chip shows a remove button only while it is set and this is given. */
  onRemove?: () => void;
  /** The menu items that pick the value, such as `DropdownMenuRadioItem`s. */
  children: ReactNode;
}

/** A filter in a toolbar: dashed "Field ▾" while unset, "Field value ▾" once set. */
export function FilterChip({ field, value, onRemove, children }: FilterChipProps) {
  return (
    <span
      className={cn(
        "inline-flex h-7 items-center rounded-md border border-input text-xs text-fg-1",
        value === null && "border-dashed",
      )}
    >
      <DropdownMenu>
        <DropdownMenuTrigger className="inline-flex h-full items-center gap-1.5 rounded-md px-2.5 hover:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring">
          {field}
          {value !== null && <span className="font-medium text-foreground">{value}</span>}
          <ChevronDownIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
        </DropdownMenuTrigger>
        <DropdownMenuContent>{children}</DropdownMenuContent>
      </DropdownMenu>
      {value !== null && onRemove !== undefined && (
        <button
          type="button"
          aria-label={`Remove the ${field} filter`}
          onClick={onRemove}
          className="mr-0.5 grid size-6 pressable place-items-center rounded-sm text-muted-foreground hover:bg-active hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring pointer-coarse:w-8"
        >
          <XIcon aria-hidden="true" className="size-3" />
        </button>
      )}
    </span>
  );
}
