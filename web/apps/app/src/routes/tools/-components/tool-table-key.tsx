import { cn } from "cn";
import { SPLIT_FILL } from "./split-bar";
import { OUTCOME_NAMES, UNSUCCESSFUL_KEYS } from "./tool-rows";

/** The key to the tools table's Unsuccessful bars. */
export function ToolTableKey() {
  return (
    <span className="flex items-center gap-x-4">
      {UNSUCCESSFUL_KEYS.map((key) => (
        <span key={key} className="inline-flex items-center gap-1.5">
          <span aria-hidden="true" className={cn("h-1.5 w-2.5", SPLIT_FILL[key])} />
          {OUTCOME_NAMES[key]}
        </span>
      ))}
    </span>
  );
}
