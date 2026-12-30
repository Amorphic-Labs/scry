import { Fragment } from "react";
import type { ReactNode } from "react";
import { formatValue } from "#/components/charts/format";
import { InfoTip } from "./info-tip";

/** Where an item shows: in its parent's line, before the "+N" button, or in the popover. */
export type CappedPlace = "line" | "popover";

interface CappedListProps<T> {
  /** The items in the order they show, so the first `limit` are the ones that matter most. */
  items: readonly T[];
  /** How many items show before the "+N" button. */
  limit: number;
  /** What the items are, in the plural, for the button's name: "Show all 12 pull requests". */
  noun: string;
  keyOf: (item: T) => string;
  renderItem: (item: T, place: CappedPlace) => ReactNode;
}

/**
 * At most `limit` items, then a "+N" button whose popover holds every item, links kept. It lays
 * its items out in its parent's flex row, so the parent decides whether they wrap or clip.
 */
export function CappedList<T>({ items, limit, noun, keyOf, renderItem }: CappedListProps<T>) {
  return (
    <>
      {items.slice(0, limit).map((item) => (
        <Fragment key={keyOf(item)}>{renderItem(item, "line")}</Fragment>
      ))}
      {items.length > limit && (
        <InfoTip
          label={`Show all ${formatValue(items.length, "count")} ${noun}`}
          trigger={<span className="text-xs">+{formatValue(items.length - limit, "count")}</span>}
        >
          <ul className="flex flex-wrap gap-x-3 gap-y-1">
            {/* The popover shows each item whole: a long one wraps rather than cut short. */}
            {items.map((item) => (
              <li key={keyOf(item)} className="flex min-w-0 *:break-all *:whitespace-normal">
                {renderItem(item, "popover")}
              </li>
            ))}
          </ul>
        </InfoTip>
      )}
    </>
  );
}
