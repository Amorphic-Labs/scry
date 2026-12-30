import XIcon from "lucide-react/icons/x";
import type { ReactNode } from "react";
import { DropdownMenu, DropdownMenuContent, DropdownMenuTrigger } from "./dropdown-menu";

interface AppliedFilterProps {
  /** The field it filters, such as "Model". */
  field: string;
  /** The chosen values as one line, such as "claude-opus-4, gpt-5". */
  value: string;
  /** Clears the filter. */
  onRemove: () => void;
  /** The menu items that change the value, such as `DropdownMenuCheckboxItem`s. */
  children: ReactNode;
}

/** An applied filter as one pill split by hairlines: "Field is | value | ×". */
export function AppliedFilter({ field, value, onRemove, children }: AppliedFilterProps) {
  return (
    <span className="inline-flex h-7 max-w-full min-w-0 items-stretch divide-x divide-input overflow-hidden rounded-md border border-input text-xs">
      <span className="flex shrink-0 items-center px-2 text-muted-foreground">{field} is</span>
      <DropdownMenu>
        <DropdownMenuTrigger
          aria-label={`${field} is ${value}`}
          className="min-w-0 truncate px-2 font-medium hover:bg-accent focus-visible:bg-accent focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring"
        >
          {value}
        </DropdownMenuTrigger>
        <DropdownMenuContent>{children}</DropdownMenuContent>
      </DropdownMenu>
      <button
        type="button"
        aria-label={`Remove the ${field} filter`}
        onClick={onRemove}
        className="grid min-w-6 shrink-0 pressable place-items-center text-muted-foreground hover:bg-accent hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring pointer-coarse:min-w-8"
      >
        <XIcon aria-hidden="true" className="size-3" />
      </button>
    </span>
  );
}
