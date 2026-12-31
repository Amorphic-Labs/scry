import { cn } from "cn";
import { useEffect, useLayoutEffect, useRef, useState } from "react";
import type { CSSProperties, ReactNode } from "react";
import CheckIcon from "lucide-react/icons/check";
import CopyIcon from "lucide-react/icons/copy";
import WrapTextIcon from "lucide-react/icons/wrap-text";
import { Button } from "./button";
import { Tooltip, TooltipContent, TooltipTrigger } from "./tooltip";

// Past this many lines the block clips to 240px behind a fade until the reader expands it.
const CLIP_LINE_COUNT = 14;

// How long the copy button shows its check after a copy.
const COPIED_MS = 1500;

// The text keeps this clear of the controls before it: the width of their left fade, `before:w-4`.
const CONTROLS_CLEAR_PX = 16;

// The room Wrap and Copy take alone: two 24px buttons, 2px between them, 8px after, and the clearance.
const CONTROLS_ROOM_PX = 74;

interface ControlsRoomStyle extends CSSProperties {
  "--controls-room": string;
}

interface CodeBlockProps {
  /** The text to show as written, newlines kept. */
  code: string;
  /**
   * Sets the code on the surface under the line it belongs to, an opened tool call's label on the
   * title-row surface, without the filled band: the left padding that lines it up with that label,
   * `pl-9`.
   */
  inset?: string;
  /** More controls before Wrap and Copy, such as a reveal of the secrets the code masks. */
  actions?: ReactNode;
  /** Opens with its lines wrapped, for a narrow column such as a side panel. */
  isWrappedAtFirst?: boolean;
}

/**
 * Code or tool output, full width inside a panel; long text clips with a fade and "Show more". Its
 * Wrap and Copy buttons float over its top right on its own background, muted and always shown, so
 * they work on touch; wrapped, only the lines beside them end before them; unwrapped, a long line runs under them
 * and reads again once scrolled. Its padding is the same in every state, so a toggle moves no text.
 */
export function CodeBlock({ code, inset, actions, isWrappedAtFirst = false }: CodeBlockProps) {
  const [isExpanded, setIsExpanded] = useState(false);
  const [isWrapped, setIsWrapped] = useState(isWrappedAtFirst);
  // The last copy's outcome and the text it copied: it shows only while the block still shows that
  // text, so a reveal that changes the code clears it.
  const [copied, setCopied] = useState<{ code: string; outcome: "copied" | "failed" } | null>(null);
  const copy = copied?.code === code ? copied.outcome : "idle";
  const controlsRef = useRef<HTMLDivElement>(null);
  // The controls' width with their edge padding, and the text's clearance: the room they take.
  const [controlsRoomPx, setControlsRoomPx] = useState(CONTROLS_ROOM_PX);
  const hasActions = actions !== undefined;
  const isLong = code.split("\n").length > CLIP_LINE_COUNT;
  const isClipped = isLong && !isExpanded;
  const controlsRoomStyle: ControlsRoomStyle = { "--controls-room": `${controlsRoomPx}px` };

  // Measured as the controls resize, as a reveal's button changes its label.
  useLayoutEffect(() => {
    const controls = controlsRef.current;
    if (controls === null) return undefined;
    const measure = () => setControlsRoomPx(controls.offsetWidth + CONTROLS_CLEAR_PX);
    // Each measure here lays out the page so far, too slow for a transcript of a thousand blocks, so
    // a block with no more than Wrap and Copy starts at their known room.
    if (hasActions) measure();
    const observer = new ResizeObserver(measure);
    observer.observe(controls);
    return () => observer.disconnect();
  }, [hasActions]);

  useEffect(() => {
    if (copied === null) return undefined;
    const timer = setTimeout(() => setCopied(null), COPIED_MS);
    return () => clearTimeout(timer);
  }, [copied]);

  let copyLabel = "Copy";
  if (copy === "copied") copyLabel = "Copied";
  else if (copy === "failed") copyLabel = "Copy failed";
  return (
    // The focus frame draws on this still wrapper, above the code and the controls, while the
    // region inside scrolls (`focus-frame`). Its background is the controls' chip's.
    <div
      className={cn(
        "focus-frame",
        inset === undefined ? "border-t border-line bg-muted" : "bg-title-row",
      )}
    >
      {/* A named region in the tab order, so a keyboard reaches the end of a long line by scrolling. */}
      <section
        // oxlint-disable-next-line jsx-a11y/no-noninteractive-tabindex -- a scrolling region must take focus to scroll by keyboard
        tabIndex={0}
        aria-label="Code"
        data-scroll-frame
        className={cn("overflow-x-auto", isClipped && "max-h-60 overflow-y-hidden mask-b-from-75%")}
      >
        <pre
          className={cn(
            "min-w-full font-mono text-xs/[18px] text-fg-1",
            isWrapped ? "w-auto wrap-anywhere whitespace-pre-wrap" : "w-max whitespace-pre",
            inset === undefined ? "py-3 pl-5" : ["pb-2", inset],
            // Unwrapped, the right padding is the controls' room: a long line's end scrolls clear
            // of them. Wrapped, only the spacer below clears them.
            isWrapped ? "pr-5" : "pr-(--controls-room)",
          )}
          style={controlsRoomStyle}
        >
          {isWrapped && (
            // Floats right at the start of the code, as tall as the controls reach into it, so
            // only the lines beside the controls end before them.
            <span
              aria-hidden="true"
              className={cn(
                "float-right w-[max(0px,calc(var(--controls-room)-1.25rem))]",
                inset === undefined ? "h-5" : "h-6",
              )}
            />
          )}
          <code>{code}</code>
        </pre>
      </section>
      <div
        ref={controlsRef}
        // A chip in the block's own background with a short fade before it, over a long line.
        className={cn(
          "absolute right-0 flex items-center gap-0.5 bg-inherit pr-2 before:pointer-events-none before:absolute before:inset-y-0 before:right-full before:w-4 before:bg-inherit before:mask-l-from-0%",
          inset === undefined ? "top-2" : "top-0",
        )}
      >
        {actions}
        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-muted-foreground aria-pressed:bg-active aria-pressed:text-foreground"
                aria-label="Wrap lines"
                aria-pressed={isWrapped}
                onClick={() => setIsWrapped((before) => !before)}
              />
            }
          >
            <WrapTextIcon aria-hidden="true" />
          </TooltipTrigger>
          <TooltipContent>{isWrapped ? "Unwrap lines" : "Wrap lines"}</TooltipContent>
        </Tooltip>
        <Tooltip>
          <TooltipTrigger
            render={
              <Button
                variant="ghost"
                size="icon-sm"
                className="text-muted-foreground"
                aria-label={copyLabel}
                onClick={() => {
                  void navigator.clipboard.writeText(code).then(
                    () => setCopied({ code, outcome: "copied" }),
                    () => setCopied({ code, outcome: "failed" }),
                  );
                }}
              />
            }
          >
            {copy === "copied" ? <CheckIcon aria-hidden="true" /> : <CopyIcon aria-hidden="true" />}
          </TooltipTrigger>
          <TooltipContent>{copyLabel}</TooltipContent>
        </Tooltip>
      </div>
      <output className="sr-only">{copy === "idle" ? "" : copyLabel}</output>
      {isLong && (
        <div className="flex justify-center p-2">
          <Button
            size="sm"
            aria-expanded={isExpanded}
            onClick={() => {
              setIsExpanded((previous) => !previous);
            }}
          >
            {isExpanded ? "Show less" : "Show more"}
          </Button>
        </div>
      )}
    </div>
  );
}
