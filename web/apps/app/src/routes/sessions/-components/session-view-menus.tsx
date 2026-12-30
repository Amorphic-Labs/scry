import ArrowDownIcon from "lucide-react/icons/arrow-down";
import ArrowUpIcon from "lucide-react/icons/arrow-up";
import Columns3Icon from "lucide-react/icons/columns-3";
import GroupIcon from "lucide-react/icons/group";
import type { ReactNode } from "react";
import { Button } from "#/components/ui/button";
import {
  DropdownMenu,
  DropdownMenuCheckboxItem,
  DropdownMenuContent,
  DropdownMenuGroup,
  DropdownMenuItem,
  DropdownMenuLabel,
  DropdownMenuRadioGroup,
  DropdownMenuRadioItem,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import type { SessionSort } from "./session-queries";
import { COLUMN_SORTS, SESSION_COLUMNS, SESSION_GROUPS } from "./sessions-table";
import type { SessionColumnKey, SessionGroup } from "./sessions-table";

/** The sort menu's keys: every column the server sorts by, then Harness, which no column holds. */
const SORT_LABELS: ReadonlyArray<{ key: SessionSort; label: string }> = [
  ...SESSION_COLUMNS.flatMap((column) => {
    const key = COLUMN_SORTS[column.key];
    return key === undefined
      ? []
      : [{ key, label: column.key === "session" ? "Title" : column.label }];
  }),
  { key: "harness", label: "Harness" },
];

/** A menu's trigger: its icon, its name (sr-only on a phone) and its current value as `children`. */
function ViewMenuTrigger({
  icon,
  label,
  children,
}: {
  icon: ReactNode;
  label: string;
  children?: ReactNode;
}) {
  return (
    // oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the trigger's label is its children, set through its render prop
    <DropdownMenuTrigger render={<Button variant="menu" />}>
      {icon}
      {/* A phone keeps the icon and the value. */}
      <span className="max-sm:sr-only">{label}</span>
      {children}
    </DropdownMenuTrigger>
  );
}

interface SessionListViewMenusProps {
  readonly group: SessionGroup;
  readonly onGroupChange: (group: SessionGroup) => void;
  readonly visibleColumns: ReadonlySet<SessionColumnKey>;
  /** Keeps the reader's pick of columns, or with null goes back to the defaults. */
  readonly onColumnsChange: (columns: ReadonlySet<SessionColumnKey> | null) => void;
  readonly sort: SessionSort;
  readonly direction: "asc" | "desc";
  readonly onSortChange: (sort: SessionSort, direction: "asc" | "desc") => void;
}

/** The sessions list's Group by, Columns and Sort menus, at the end of its title row. */
export function SessionListViewMenus({
  group,
  onGroupChange,
  visibleColumns,
  onColumnsChange,
  sort,
  direction,
  onSortChange,
}: SessionListViewMenusProps) {
  const sortLabel = SORT_LABELS.find((option) => option.key === sort)?.label ?? sort;
  const SortArrow = direction === "asc" ? ArrowUpIcon : ArrowDownIcon;
  return (
    <>
      <DropdownMenu>
        <ViewMenuTrigger icon={<GroupIcon aria-hidden="true" />} label="Group by">
          {group !== "none" && <span className="text-foreground">{SESSION_GROUPS[group]}</span>}
        </ViewMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-40">
          <DropdownMenuGroup>
            <DropdownMenuLabel>Group the loaded rows by</DropdownMenuLabel>
            <DropdownMenuRadioGroup
              value={group}
              onValueChange={(value: SessionGroup) => onGroupChange(value)}
            >
              {Object.entries(SESSION_GROUPS).map(([value, label]) => (
                <DropdownMenuRadioItem key={value} value={value} closeOnClick>
                  {label}
                </DropdownMenuRadioItem>
              ))}
            </DropdownMenuRadioGroup>
          </DropdownMenuGroup>
        </DropdownMenuContent>
      </DropdownMenu>
      <DropdownMenu>
        <ViewMenuTrigger icon={<Columns3Icon aria-hidden="true" />} label="Columns">
          <span className="text-foreground tabular-nums">
            {visibleColumns.size}/{SESSION_COLUMNS.length}
          </span>
        </ViewMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-44">
          {SESSION_COLUMNS.map((column) => (
            <DropdownMenuCheckboxItem
              key={column.key}
              checked={visibleColumns.has(column.key)}
              // The title links each row to its session, so it always shows.
              disabled={column.key === "session"}
              onCheckedChange={(checked) => {
                const next = new Set(visibleColumns);
                if (checked) next.add(column.key);
                else next.delete(column.key);
                onColumnsChange(next);
              }}
            >
              {column.label}
            </DropdownMenuCheckboxItem>
          ))}
          <DropdownMenuSeparator />
          <DropdownMenuItem onClick={() => onColumnsChange(null)}>Default columns</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
      <DropdownMenu>
        <ViewMenuTrigger icon={<SortArrow aria-hidden="true" />} label="Sort">
          <span className="text-foreground">{sortLabel}</span>
        </ViewMenuTrigger>
        <DropdownMenuContent align="end" className="min-w-40">
          <DropdownMenuRadioGroup
            value={sort}
            onValueChange={(value: SessionSort) => onSortChange(value, direction)}
          >
            {SORT_LABELS.map(({ key, label }) => (
              <DropdownMenuRadioItem key={key} value={key} closeOnClick>
                {label}
              </DropdownMenuRadioItem>
            ))}
          </DropdownMenuRadioGroup>
          <DropdownMenuSeparator />
          <DropdownMenuRadioGroup
            value={direction}
            onValueChange={(value: "asc" | "desc") => onSortChange(sort, value)}
          >
            <DropdownMenuRadioItem value="desc" closeOnClick>
              Descending
            </DropdownMenuRadioItem>
            <DropdownMenuRadioItem value="asc" closeOnClick>
              Ascending
            </DropdownMenuRadioItem>
          </DropdownMenuRadioGroup>
        </DropdownMenuContent>
      </DropdownMenu>
    </>
  );
}
