import type { QueryResultOutput } from "@scry/api/model";
import Columns3Icon from "lucide-react/icons/columns-3";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";

interface ResultColumnsMenuProps {
  answer: QueryResultOutput;
  hidden: ReadonlySet<number>;
  onChange: (hidden: ReadonlySet<number>) => void;
}

/** The grid's Columns menu, for the results' title row: each result column shown or hidden. */
export function ResultColumnsMenu({ answer, hidden, onChange }: ResultColumnsMenuProps) {
  return (
    <DropdownMenu>
      {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the trigger's label is its children, set through its render prop */}
      <DropdownMenuTrigger render={<Button variant="menu" />}>
        <Columns3Icon aria-hidden="true" />
        <span className="max-sm:sr-only">Columns</span>
        <span className="text-foreground tabular-nums">
          {answer.columns.length - hidden.size}/{answer.columns.length}
        </span>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end" className="max-h-96 min-w-44">
        {answer.columns.map((column, index) => (
          <DropdownMenuCheckboxItem
            // oxlint-disable-next-line react/no-array-index-key -- result columns are positional, immutable and may share names
            key={`${index}:${column}`}
            checked={!hidden.has(index)}
            // The last shown column stays, so the grid never loses every column.
            disabled={!hidden.has(index) && hidden.size === answer.columns.length - 1}
            onCheckedChange={(checked) => {
              const next = new Set(hidden);
              if (checked) next.delete(index);
              else next.add(index);
              onChange(next);
            }}
          >
            <span className="font-mono text-xs">{column}</span>
          </DropdownMenuCheckboxItem>
        ))}
        <DropdownMenuSeparator />
        <DropdownMenuItem onClick={() => onChange(new Set())}>All columns</DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  );
}
