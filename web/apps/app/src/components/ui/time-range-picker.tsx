import CalendarIcon from "lucide-react/icons/calendar";
import ChevronDownIcon from "lucide-react/icons/chevron-down";
import { useId, useRef, useState } from "react";
import type { FormEvent, ReactElement, ReactNode } from "react";
import { Button } from "./button";
import { Input } from "./input";
import { Popover, PopoverContent, PopoverTrigger } from "./popover";
import {
  DAY_MS,
  HOUR_MS,
  MINUTE_MS,
  parseTimeRange,
  rangeLabel,
  rangeSearchValue,
} from "#/lib/time-range";
import type { TimeRange } from "#/lib/time-range";

// Each preset reads as the search value it writes, such as `24h` or `2d`.
const PRESETS = [
  15 * MINUTE_MS,
  30 * MINUTE_MS,
  HOUR_MS,
  3 * HOUR_MS,
  6 * HOUR_MS,
  12 * HOUR_MS,
  DAY_MS,
  2 * DAY_MS,
  7 * DAY_MS,
  14 * DAY_MS,
  30 * DAY_MS,
  90 * DAY_MS,
].map((durationMs) => ({ durationMs, label: rangeSearchValue({ kind: "relative", durationMs }) }));

// A chip of the picker, a preset or a zone: `bg-3`, since `bg-2` matches the popover in dark; the
// selected chip sits on the active ground, as a segmented control marks its selected segment.
const CHIP_CLASS =
  "bg-bg-3 tabular-nums aria-pressed:bg-active aria-pressed:text-foreground pointer-coarse:min-h-10";

interface TimeRangePickerProps {
  /** The range the app shows. */
  range: TimeRange;
  onRangeChange: (range: TimeRange) => void;
  /** The IANA time zone times read in, such as "UTC": shown, and used to read typed dates. */
  timeZone: string;
  /** The zones the install offers, which the reader picks `timeZone` from; undefined while they load. */
  timeZones: readonly string[] | undefined;
  onTimeZoneChange: (timeZone: string) => void;
  /** The button that opens the picker, in place of the range's name: the narrow top bar's "● 7d ▾". */
  trigger?: ReactElement;
  /** Rows under the time zone, such as the narrow top bar's compare and refresh. */
  children?: ReactNode;
}

/** The app's time range: presets from 15m to 90d, a typed range and the time zone. */
export function TimeRangePicker({
  range,
  onRangeChange,
  timeZone,
  timeZones,
  onTimeZoneChange,
  trigger,
  children,
}: TimeRangePickerProps) {
  const [isOpen, setIsOpen] = useState(false);
  const [typed, setTyped] = useState("");
  const [isInvalid, setIsInvalid] = useState(false);
  const inputId = useId();
  const errorId = useId();
  const selectedPresetRef = useRef<HTMLButtonElement>(null);
  const selected = PRESETS.find(
    (preset) => range.kind === "relative" && range.durationMs === preset.durationMs,
  );

  const selectRange = (next: TimeRange) => {
    onRangeChange(next);
    setIsOpen(false);
  };

  const handleApply = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const parsed = parseTimeRange(typed, { nowMs: Date.now(), timeZone });
    setIsInvalid(parsed === null);
    if (parsed !== null) {
      setTyped("");
      selectRange(parsed);
    }
  };

  return (
    <Popover open={isOpen} onOpenChange={setIsOpen}>
      <PopoverTrigger
        render={
          trigger ?? (
            // The bar's one bordered control; compare and refresh stay ghost.
            <Button className="max-w-40">
              <CalendarIcon aria-hidden="true" />
              <span className="truncate">{rangeLabel(range, timeZone)}</span>
              <ChevronDownIcon aria-hidden="true" />
            </Button>
          )
        }
      />
      {/* Opens on the selected preset, so the focus ring and the selection mark one chip. */}
      <PopoverContent
        align="end"
        // Stay with the sticky bar even in the frame the page underneath scrolls.
        positionMethod="fixed"
        className="w-90 gap-3 p-4 pointer-coarse:gap-4"
        initialFocus={() => selectedPresetRef.current ?? true}
      >
        <fieldset className="flex flex-col gap-1">
          <legend className="mb-1 text-xs text-muted-foreground">Last</legend>
          <div className="grid grid-cols-4 gap-1">
            {PRESETS.map((preset) => {
              const isSelected = selected === preset;
              return (
                <Button
                  key={preset.label}
                  ref={isSelected ? selectedPresetRef : undefined}
                  variant="secondary"
                  size="sm"
                  aria-pressed={isSelected}
                  className={CHIP_CLASS}
                  onClick={() => {
                    selectRange({ kind: "relative", durationMs: preset.durationMs });
                  }}
                >
                  {preset.label}
                </Button>
              );
            })}
          </div>
        </fieldset>
        <form onSubmit={handleApply} className="flex flex-col gap-1">
          <div className="flex flex-wrap items-baseline justify-between gap-x-2 gap-y-1 text-xs">
            <label htmlFor={inputId} className="text-muted-foreground">
              Custom range
            </label>
            {selected === undefined && (
              <span className="tabular-nums">{rangeLabel(range, timeZone)}</span>
            )}
          </div>
          <div className="flex gap-2">
            <Input
              id={inputId}
              value={typed}
              placeholder="Last 6h or two dates"
              aria-invalid={isInvalid}
              aria-describedby={isInvalid ? errorId : undefined}
              className="tabular-nums"
              onChange={(event) => {
                setTyped(event.target.value);
                setIsInvalid(false);
              }}
            />
            <Button type="submit">Apply</Button>
          </div>
          {isInvalid && (
            <p id={errorId} className="text-xs text-critical">
              Type a duration such as “last 6h”, or two dates such as “2026-10-26 22:00 to now”.
            </p>
          )}
        </form>
        {timeZones !== undefined && timeZones.length > 1 ? (
          <fieldset className="flex flex-col gap-1">
            <legend className="mb-1 text-xs text-muted-foreground">Time zone</legend>
            <div className="flex flex-wrap gap-1">
              {timeZones.map((zone) => (
                <Button
                  key={zone}
                  variant="secondary"
                  size="sm"
                  aria-pressed={zone === timeZone}
                  className={CHIP_CLASS}
                  onClick={() => {
                    onTimeZoneChange(zone);
                  }}
                >
                  {zone}
                </Button>
              ))}
            </div>
          </fieldset>
        ) : (
          <div className="flex items-center justify-between text-xs text-fg-1">
            Time zone
            <span className="font-mono">{timeZone}</span>
          </div>
        )}
        {children}
      </PopoverContent>
    </Popover>
  );
}
