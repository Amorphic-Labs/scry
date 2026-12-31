import { cn } from "cn";
import { useEffect, useRef, useState } from "react";
import type { CSSProperties, RefObject } from "react";
import { countOf } from "#/components/charts/format";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { spendReading } from "#/components/spend-amount";
import { dollarAmounts, presentBillingKinds, useSpendBasis } from "#/lib/billing";
import type { TurnFacts } from "./session-steps";
import { turnDurationText } from "./session-steps";
import { CardDivider, CardNote, CardRow, CardTitle } from "#/components/ui/hover-card";

// The transcript's height keeps still this long before the rail places its ticks again.
const SETTLED_MS = 100;

/** One turn as its tick on the rail shows it. */
export interface RailTurn {
  /** The id of the turn's section in the conversation, which the tick scrolls to. */
  readonly elementId: string;
  readonly number: number;
  readonly prompt: string | null;
  readonly reply: string | null;
  /** Its timeline figures; null when the timeline holds no such turn. */
  readonly facts: TurnFacts | null;
}

/** Where each tick and the band sit on the rail, as fractions of the conversation's height. */
interface RailLayout {
  readonly ticks: ReadonlyMap<string, number>;
}

interface TurnRailProps {
  turns: readonly RailTurn[];
  /** The conversation's turns, whose height the rail maps onto its own. */
  conversationRef: RefObject<HTMLDivElement | null>;
  /** The transcript pane whose viewport and scroll position the band follows. */
  scrollRef: RefObject<HTMLElement | null>;
}

/**
 * The turn rail: a minimap gutter along the conversation's right edge, a tick at each turn's place
 * in it, red for a turn with an error and amber for one with a denial, and a band over the part in
 * view. A tick's hover card shows the prompt and the reply's start; a click scrolls to the turn.
 */
export function TurnRail({ turns, conversationRef, scrollRef }: TurnRailProps) {
  const [layout, setLayout] = useState<RailLayout | null>(null);
  const railRef = useRef<HTMLElement>(null);
  const bandRef = useRef<HTMLElement>(null);
  // The turns' sections, as one key, so the rail measures again only when they change.
  const sectionIds = turns.map((turn) => turn.elementId).join(" ");

  // The rail mirrors the transcript pane's layout and scroll, which only the DOM knows.
  useEffect(() => {
    const conversation = conversationRef.current;
    const scrollPane = scrollRef.current;
    const rail = railRef.current;
    if (conversation === null || scrollPane === null || rail === null) return undefined;
    let ticks: ReadonlyMap<string, number> = new Map();
    const paintScroll = () => {
      const { height } = conversation.getBoundingClientRect();
      if (height === 0) return;
      const top = Math.max(0, scrollPane.scrollTop / height);
      const bottom = Math.min(1, (scrollPane.scrollTop + scrollPane.clientHeight) / height);
      bandRef.current?.style.setProperty("--top", `${String(top * 100)}%`);
      bandRef.current?.style.setProperty("--height", `${String(Math.max(0, bottom - top) * 100)}%`);
      // The reference reading position is 40% down the pane, beneath its sticky turn heading.
      const readingAt = (scrollPane.scrollTop + scrollPane.clientHeight * 0.4) / height;
      let activeId: string | null = null;
      for (const [id, at] of ticks) {
        if (activeId === null || at <= readingAt) activeId = id;
      }
      for (const tick of rail.querySelectorAll<HTMLElement>("[data-turn-id]")) {
        if (tick.dataset["turnId"] === activeId) tick.setAttribute("aria-current", "location");
        else tick.removeAttribute("aria-current");
      }
    };
    const measure = () => {
      const box = conversation.getBoundingClientRect();
      if (box.height === 0 || !rail.checkVisibility()) return;
      ticks = new Map(
        sectionIds.split(" ").map((sectionId) => {
          const section = document.getElementById(sectionId);
          const top = section === null ? 0 : section.getBoundingClientRect().top - box.top;
          return [sectionId, top / box.height] as const;
        }),
      );
      setLayout({ ticks });
      paintScroll();
    };
    // A turn takes its real height as it first comes near the view, so a scroll changes the height
    // on most frames, and to place the ticks takes longer than a frame.
    let settled: ReturnType<typeof setTimeout> | undefined;
    const observer = new ResizeObserver(() => {
      clearTimeout(settled);
      settled = setTimeout(measure, SETTLED_MS);
    });
    observer.observe(conversation);
    observer.observe(scrollPane);
    measure();
    scrollPane.addEventListener("scroll", paintScroll, { passive: true });
    window.addEventListener("resize", measure);
    return () => {
      clearTimeout(settled);
      observer.disconnect();
      scrollPane.removeEventListener("scroll", paintScroll);
      window.removeEventListener("resize", measure);
    };
  }, [conversationRef, scrollRef, sectionIds]);

  return (
    // A fixed gutter: the rail's marks are all positioned, so no content gives it a width.
    <nav
      ref={railRef}
      aria-label="Turns"
      className="hidden w-10 shrink-0 border-l border-line min-[1100px]:block"
    >
      <div className="h-full py-3">
        <div className="relative h-full">
          <i aria-hidden="true" className="absolute inset-y-0 left-1/2 w-px bg-input" />
          <ViewBand bandRef={bandRef} />
          {turns.map((turn, index) => (
            <RailTick
              key={turn.elementId}
              turn={turn}
              // Until the page is measured, the ticks spread evenly in turn order.
              at={layout?.ticks.get(turn.elementId) ?? index / Math.max(1, turns.length)}
              isFirst={index === 0}
            />
          ))}
        </div>
      </div>
    </nav>
  );
}

interface BandStyle extends CSSProperties {
  "--top": string;
  "--height": string;
}

/** The scroll handler paints the visible band without rendering React on every scroll. */
function ViewBand({ bandRef }: { bandRef: RefObject<HTMLElement | null> }) {
  const bandStyle: BandStyle = {
    "--top": "0%",
    "--height": "0%",
  };
  return (
    <i
      ref={bandRef}
      aria-hidden="true"
      style={bandStyle}
      className="absolute inset-x-1.5 top-(--top) h-(--height) rounded-sm bg-foreground/7 ring-1 ring-input ring-inset"
    />
  );
}

interface TickStyle extends CSSProperties {
  "--at": string;
}

/** A tick's color: red for a turn with an error, amber for one with a denial, else grey. */
function tickFill(errorCount: number, deniedCount: number): string {
  if (errorCount > 0) return "bg-critical";
  if (deniedCount > 0) return "bg-warning";
  return "bg-fg-3";
}

function RailTick({ turn, at, isFirst }: { turn: RailTurn; at: number; isFirst: boolean }) {
  const errorCount = turn.facts?.errorCount ?? 0;
  const deniedCount = turn.facts?.deniedCount ?? 0;
  // The turn's spend: its split, or a dash where every call is unpriced, with why.
  const basis = useSpendBasis();
  const calls = turn.facts?.calls ?? null;
  const spend = calls === null ? null : spendReading(calls.cost, calls.unpricedLineCount, basis);
  // Its split by billing kind reads only where some kind holds spend.
  const hasBillingKinds =
    calls !== null && presentBillingKinds(dollarAmounts(calls.cost)).length > 0;
  const tickStyle: TickStyle = { "--at": `${String(at * 100)}%` };
  return (
    <Tooltip>
      <TooltipTrigger
        render={
          <button
            type="button"
            aria-label={`Turn ${String(turn.number)}${turn.prompt === null ? "" : `: ${turn.prompt}`}`}
            aria-current={isFirst ? "location" : undefined}
            data-turn-id={turn.elementId}
            onClick={() => {
              document.getElementById(turn.elementId)?.scrollIntoView({ block: "start" });
            }}
            style={tickStyle}
            className="group/tick absolute inset-x-0 top-(--at) -mt-1.5 grid h-3 place-items-center focus-visible:outline-2 focus-visible:outline-ring"
          />
        }
      >
        <i
          aria-hidden="true"
          className={cn(
            "h-0.5 w-3 rounded-full group-hover/tick:w-4.5 group-focus-visible/tick:w-4.5",
            tickFill(errorCount, deniedCount),
            "group-aria-[current=location]/tick:w-5",
            errorCount + deniedCount === 0 && "group-aria-[current=location]/tick:bg-foreground",
            errorCount + deniedCount > 0 && "group-aria-[current=location]/tick:h-0.75",
          )}
        />
      </TooltipTrigger>
      <TooltipContent side="left">
        {/* The shared card: the turn, its prompt and reply, then its figures as rows. */}
        <CardTitle>Turn {turn.number}</CardTitle>
        <p className="line-clamp-2">{turn.prompt ?? `Turn ${String(turn.number)}`}</p>
        {turn.reply !== null && <CardNote>{turn.reply}</CardNote>}
        {turn.facts !== null && (
          <CardDivider>
            {spend !== null && <CardRow name="Cost">{spend.amount}</CardRow>}
            {hasBillingKinds && spend !== null && spend.split !== null && (
              <CardRow name="By billing kind">{spend.split}</CardRow>
            )}
            <CardRow name="Duration">{turnDurationText(turn.facts)}</CardRow>
            {errorCount > 0 && (
              <CardRow name="Errors">
                <span className="text-critical">{countOf(errorCount, "error")}</span>
              </CardRow>
            )}
            {deniedCount > 0 && (
              <CardRow name="Denied">
                <span className="text-warning">{deniedCount}</span>
              </CardRow>
            )}
          </CardDivider>
        )}
        {spend?.notes.map((note) => (
          <CardNote key={note}>{note}</CardNote>
        ))}
      </TooltipContent>
    </Tooltip>
  );
}
