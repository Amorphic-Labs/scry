import { cn } from "cn";

interface FigureNumberProps {
  text: string;
  /** Muted, for a value kept from before a failed refresh. */
  isStale: boolean;
}

/**
 * A formatted figure with its unit ("$", "M", "%", " s") set smaller and lighter than its digits;
 * a leading sign keeps the digits' size.
 */
export function FigureNumber({ text, isStale }: FigureNumberProps) {
  // Split keeps the separators: the odd parts are the unit's runs. A leading sign stays out of
  // the first, so "-$3" sets only its "$" as a unit.
  const [, sign = "", rest = text] = /^([-−+]?)(.*)$/su.exec(text) ?? [];
  const parts = rest.split(/([^\d.,]+)/u);
  return (
    <span
      className={cn(
        "text-2xl/7.5 font-medium tracking-figure tabular-nums max-sm:text-xl/7.5",
        isStale && "text-muted-foreground",
      )}
    >
      {sign}
      {parts.map((part, index) =>
        index % 2 === 1 ? (
          <span
            // oxlint-disable-next-line react/no-array-index-key -- a formatted value's parts never reorder
            key={index}
            className={cn("text-figure-unit tracking-normal", !isStale && "text-fg-1")}
          >
            {part}
          </span>
        ) : (
          part
        ),
      )}
    </span>
  );
}
