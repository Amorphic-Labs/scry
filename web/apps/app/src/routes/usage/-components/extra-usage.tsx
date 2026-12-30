import { getExtraUsageQueryOptions } from "@scry/api/endpoints/quota/quota";
import { useQuery } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import { NO_VALUE, formatDateTime, formatMoney } from "#/components/charts/format";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { useIsBelow } from "#/lib/breakpoints";
import { isConnectionLimited } from "#/lib/connection";
import type { ReadAt } from "#/lib/metric-reads";
import { PRELOAD_ONLY } from "#/lib/slow-read";
import { HOUR_MS } from "#/lib/time-range";
import { stateOf } from "./panel-state";
import { extraUsageRows } from "./quota-data";
import type { ExtraUsageOff } from "./quota-data";
import { EXTRA_USAGE_LOOKBACK_DAYS, extraUsageOptions } from "./quota-queries";
import type { WidthStyle } from "#/lib/css-var-style";

/**
 * A counter whose latest reading falls in an hour that ended this long ago is stale: the quota
 * poll reads several times an hour while the login has extra usage on.
 */
const STALE_AFTER_MS = HOUR_MS;

interface ExtraUsageProps {
  at: ReadAt;
  /** The zone the hours are cut in, which names a stale reading's time. */
  timeZone: string;
  isPageStale: boolean;
  hasShown: boolean;
  isPageReady: boolean;
}

/** "Extra usage off since Nov 9, 11:22 (organisation limit)", or for a state older than every reading the state read, "off for at least 30 days". */
function offText(off: ExtraUsageOff, readingsDays: number, timeZone: string): string {
  const since =
    off.sinceMs === null
      ? `for at least ${String(readingsDays)} days`
      : `since ${formatDateTime(off.sinceMs, timeZone)}`;
  return `Extra usage off ${since}${off.reason === null ? "" : ` (${off.reason})`}`;
}

/** What a row says beside its bar: why an account is off, or since when its counter went unread. */
function noteOf(
  off: ExtraUsageOff | null,
  staleReading: { readingHourMs: number; spentUsd: number } | null,
  readingsDays: number,
  timeZone: string,
): string | null {
  if (off !== null) return offText(off, readingsDays, timeZone);
  if (staleReading === null) return null;
  return `No reading since ${formatDateTime(staleReading.readingHourMs + HOUR_MS, timeZone)}, last ${formatMoney(staleReading.spentUsd)}`;
}

/** Each login's latest counter, with when and why extra usage stopped if known. */
export function ExtraUsage({ at, timeZone, isPageStale, hasShown, isPageReady }: ExtraUsageProps) {
  const isNarrow = useIsBelow("lg");
  // Let the first chart draw and its subscribers settle before starting a desktop
  // preload. An immediate mount and unmount would cancel the read and start it twice.
  const canPreload = !isNarrow && isPageReady && !hasShown;
  const [hasPainted, setHasPainted] = useState(false);
  useEffect(() => {
    if (!canPreload || hasPainted) return undefined;
    const frame = requestAnimationFrame(() => setHasPainted(true));
    return () => cancelAnimationFrame(frame);
  }, [canPreload, hasPainted]);
  // Leave failed preloads inactive. They retry when the panel appears and don't
  // mark the visible page stale. Manual refresh can still update a warm answer.
  const history = useQuery({
    ...extraUsageOptions(at),
    ...(hasShown ? {} : { meta: PRELOAD_ONLY }),
    enabled: ({ state }) =>
      hasShown ||
      (canPreload &&
        hasPainted &&
        !isConnectionLimited() &&
        state.status !== "error" &&
        (state.data === undefined || state.isInvalidated)),
  });
  const states = useQuery({ ...getExtraUsageQueryOptions(), enabled: hasShown });
  const rows =
    history.data === undefined || states.data === undefined
      ? null
      : extraUsageRows(history.data.data, states.data.data);
  const state = stateOf([history, states], {
    emptyMessage:
      rows !== null && rows.length === 0
        ? `No extra usage in the last ${EXTRA_USAGE_LOOKBACK_DAYS} days`
        : null,
    isPageStale,
  });
  const isStale = (latest: { readingHourMs: number }) =>
    history.dataUpdatedAt - (latest.readingHourMs + HOUR_MS) > STALE_AFTER_MS;
  // The scale covers the bars drawn, which a stale reading doesn't get.
  const maxSpent = Math.max(
    0,
    ...(rows ?? []).map(({ latest }) => (latest === null || isStale(latest) ? 0 : latest.spentUsd)),
  );
  const readingsDays = states.data?.data.readings_days ?? EXTRA_USAGE_LOOKBACK_DAYS;
  return (
    <Panel
      title="Extra usage"
      info={
        <InfoTip label="About extra usage">
          Money billed past the plan&apos;s windows this billing period, at each account&apos;s
          latest reading in the last {EXTRA_USAGE_LOOKBACK_DAYS} days.
        </InfoTip>
      }
      sub="this billing period"
      body="flush"
      emptySize="compact"
      skeleton={
        <div aria-hidden="true">
          <div className="h-8" />
          <SkeletonRows rows={2} />
        </div>
      }
      state={state}
    >
      <Table aria-label="Extra usage by account">
        <TableHeader>
          <TableRow>
            <TableHead>Account</TableHead>
            <TableHead isFill>
              <span className="sr-only">Share bar</span>
            </TableHead>
            <TableHead variant="numeric">Spent</TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {(rows ?? []).map(({ id, harness, name, latest, off }) => {
            const hasStaleReading = latest !== null && isStale(latest);
            // An account that is off says why instead of when its counter was last read.
            const note = noteOf(off, hasStaleReading ? latest : null, readingsDays, timeZone);
            const bar: WidthStyle = {
              "--w": `${String(latest === null ? 0 : (latest.spentUsd / maxSpent) * 100)}%`,
            };
            return (
              <TableRow key={id}>
                <TableCell>
                  <span className="flex min-w-0 items-center gap-1.5">
                    <HarnessMark harness={harness} />
                    <span className="w-max max-w-64 truncate max-sm:max-w-28">{name}</span>
                    {note !== null && (
                      // Raised over the row so its card opens on hover.
                      <span className="relative z-1 flex">
                        <WarningTip message={note} />
                      </span>
                    )}
                  </span>
                </TableCell>
                {/* Each account's spend on one scale, the largest filling the space after the name. */}
                <TableCell variant="chart">
                  {latest !== null && !hasStaleReading && maxSpent > 0 && (
                    <TruncatedText
                      className="relative block h-3 overflow-visible"
                      tip={
                        <>
                          <CardTitle>{name}</CardTitle>
                          <CardRow name="Spent this billing period">
                            {formatMoney(latest.spentUsd)}
                          </CardRow>
                        </>
                      }
                    >
                      <span aria-hidden="true" className="relative block h-3">
                        <span
                          className="absolute inset-y-0.5 left-0 w-(--w) bg-primary"
                          style={bar}
                        />
                      </span>
                    </TruncatedText>
                  )}
                </TableCell>
                <TableCell variant="numeric">
                  {latest === null || hasStaleReading ? NO_VALUE : formatMoney(latest.spentUsd)}
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </Panel>
  );
}
