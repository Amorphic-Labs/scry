import { cn } from "cn";
import InfoIcon from "lucide-react/icons/info";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { useRef, useState } from "react";
import { flushSync } from "react-dom";
import type { ReactNode } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "./popover";

/**
 * How the tip is open: by keyboard focus, which leaves the focus on the button, or by a hover or
 * a press. `dismissed` is closed by Escape or a press, so the focus coming back to the button
 * doesn't open it again until the focus leaves.
 */
type TipState = "closed" | "dismissed" | "focus" | "open";

interface InfoTipBaseProps {
  /** The button's accessible name, such as "About Spend". */
  label: string;
  /**
   * The button's place in the Tab order; -1 keeps it out but reachable by pointer and tap, as for
   * a figure that isn't selected.
   */
  tabIndex?: number;
  /** What the tip explains, as short paragraphs or a table. */
  children: ReactNode;
}

/** A tip drawn as an icon. */
interface IconTipProps extends InfoTipBaseProps {
  trigger?: never;
  /** `warning` draws an amber warning icon, for a caveat that holds right now (`WarningTip`). */
  tone?: "info" | "warning";
}

/** A tip drawn as its own content, which takes no icon's tone. */
interface TriggerTipProps extends InfoTipBaseProps {
  /** What the button shows, such as a capped list's "+9". */
  trigger: ReactNode;
  tone?: never;
}

type InfoTipProps = IconTipProps | TriggerTipProps;

/**
 * An info button whose popover holds a definition or a caveat (web/DESIGN.md "Hover cards"), or,
 * with a `trigger`, any button whose popover holds more of what it stands for, such as a capped
 * list's whole list. It opens on hover after the tooltips' delay, on keyboard focus with the focus
 * kept on the button, and on a press or a tap, which moves the focus into it; Escape closes it and
 * returns the focus.
 */
export function InfoTip({ label, trigger, tabIndex, children, tone = "info" }: InfoTipProps) {
  const [state, setState] = useState<TipState>("closed");
  const popupRef = useRef<HTMLDivElement>(null);
  return (
    <Popover
      open={state === "focus" || state === "open"}
      onOpenChange={(open, details) => {
        // A press on a tip the focus opened (Enter, Space or a click) moves the focus into it, so a
        // keyboard reaches what it holds, rather than closing it. The state settles first, so the
        // button's blur reads it.
        if (state === "focus" && details.reason === "trigger-press") {
          flushSync(() => setState("open"));
          popupRef.current?.focus();
        } else if (open) setState("open");
        else
          setState(
            details.reason === "escape-key" || details.reason === "trigger-press"
              ? "dismissed"
              : "closed",
          );
      }}
    >
      <PopoverTrigger
        openOnHover
        delay={400}
        aria-label={label}
        {...(tabIndex === undefined ? {} : { tabIndex })}
        // A mouse press focuses without `:focus-visible`, so only the keyboard's focus opens it.
        onFocus={(event) => {
          if (state === "closed" && event.currentTarget.matches(":focus-visible")) {
            setState("focus");
          }
        }}
        // An open popover guards the Tab order around its trigger, which would hold the focus here,
        // so a tip the focus opened closes before Tab moves on.
        onKeyDown={(event) => {
          if (event.key === "Tab" && state === "focus") flushSync(() => setState("closed"));
        }}
        onBlur={() => {
          if (state === "focus" || state === "dismissed") setState("closed");
        }}
        className={cn(
          "inline-flex h-6 shrink-0 pressable items-center justify-center rounded-sm text-muted-foreground hover:text-foreground focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring",
          // A trigger such as "+9" sits above a row's stretched link, so the pointer reaches it.
          trigger === undefined ? "w-6" : "relative z-1 px-1",
        )}
      >
        {trigger ??
          (tone === "warning" ? (
            <TriangleAlertIcon aria-hidden="true" data-tip-icon className="size-3 text-warning" />
          ) : (
            <InfoIcon aria-hidden="true" data-tip-icon className="size-3" />
          ))}
      </PopoverTrigger>
      <PopoverContent ref={popupRef} initialFocus={state !== "focus"} variant="hover-card">
        {children}
      </PopoverContent>
    </Popover>
  );
}

interface WarningTipProps extends Pick<InfoTipBaseProps, "tabIndex"> {
  /**
   * The caveat in plain words, as what it means for the figures: "1,200 GPT 5.6 Terra calls have no
   * price, so Spent leaves them out", or several, each its own line. It is also the icon's
   * accessible name.
   */
  message: string | readonly string[];
  /** What the reader can do about it, such as a link that adds a price. */
  action?: ReactNode;
}

/**
 * A caveat that holds right now about a figure, column or section (web/DESIGN.md "States"): an
 * amber warning icon right after its info icon, or in that place where it has none, whose hover
 * card holds only the caveat and its action. Never visible text or a row of its own.
 */
export function WarningTip({ message, action, tabIndex }: WarningTipProps) {
  return (
    <InfoTip
      label={typeof message === "string" ? message : message.join(" ")}
      tone="warning"
      {...(tabIndex === undefined ? {} : { tabIndex })}
    >
      {typeof message === "string" ? (
        <p className="text-foreground">{message}</p>
      ) : (
        <ul className="flex flex-col gap-1.5 text-foreground">
          {message.map((caveat) => (
            <li key={caveat}>{caveat}</li>
          ))}
        </ul>
      )}
      {action}
    </InfoTip>
  );
}

/**
 * The room a `WarningTip` takes, kept while no caveat holds, where something follows the icons,
 * so the warning appearing moves nothing.
 */
export function WarningSlot() {
  return <span aria-hidden="true" className="inline-block size-6 shrink-0" />;
}
