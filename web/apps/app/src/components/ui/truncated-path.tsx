import { cn } from "cn";
import { useRowTooltip } from "./row-tooltip";
import { Tooltip, TooltipContent, TooltipTrigger } from "./tooltip";

interface TruncatedPathProps {
  /** A path such as "platform/services/ingest/otel-bridge"; text without a slash ends in "…". */
  path: string;
  /** The tooltip's text, such as the path with the commit it was at; the whole path when omitted. */
  tip?: string;
  className?: string;
}

interface PathStyle extends React.CSSProperties {
  "--tail-length": number;
}

/**
 * A path that, when too long for its box, drops its middle rather than its end, so the last
 * segment, the part that names it, stays readable: "platform/serv…/otel-bridge". It sets the
 * monospace font its cut relies on, and is as wide as the path or its container, whichever is
 * narrower. The whole path, or `tip`, shows in a tooltip on hover, above a row's stretched link,
 * and while its row's own target holds the focus, and stays whole in the text a screen reader
 * reads.
 */
export function TruncatedPath({ path, tip = path, className }: TruncatedPathProps) {
  const { open, onOpenChange, isInstant } = useRowTooltip();
  const cut = path.lastIndexOf("/");
  const tail = cut <= 0 ? "" : path.slice(cut);
  const pathStyle: PathStyle = { "--tail-length": tail.length };
  // The cut counts each UTF-16 unit as 1ch, which holds for printable ASCII; any other path, such
  // as CJK in a wider fallback face or a combining mark, gives way where its box ends.
  const isPrintableAscii = /^[\u0020-\u007E]*$/u.test(path);
  return (
    <Tooltip open={open} onOpenChange={onOpenChange}>
      <TooltipTrigger
        render={
          // The box takes the path's laid-out width, capped by its container, so the cut's
          // percentages resolve in a row whose width comes from its content, such as a header's
          // line of facts, as in a table cell.
          <span
            className={cn(
              "relative z-1 flex w-max max-w-full min-w-0 font-mono [--char:calc(1ch+1px/64)]",
              className,
            )}
            style={pathStyle}
          />
        }
      >
        {/* A cut head's box ends on a whole character, so its ellipsis meets the tail with no
            gap: in a monospace font a character is 1ch, which Chrome lays out rounded up to
            1/64px, so a pixel's slack keeps a head that fits whole from losing its last
            character. Three characters of the head stay, so a cut path still shows where it
            starts. */}
        <span
          className={cn(
            "min-w-[calc(3*var(--char))] truncate",
            isPrintableAscii &&
              "max-w-[max(3*var(--char),round(down,100%-var(--tail-length)*var(--char)+1px,var(--char)))]",
          )}
        >
          {path.slice(0, path.length - tail.length)}
        </span>
        {tail !== "" && (
          <span className="max-w-[calc(100%-3*var(--char))] shrink-0 truncate">{tail}</span>
        )}
      </TooltipTrigger>
      <TooltipContent className="font-mono" isInstant={isInstant}>
        {tip}
      </TooltipContent>
    </Tooltip>
  );
}
