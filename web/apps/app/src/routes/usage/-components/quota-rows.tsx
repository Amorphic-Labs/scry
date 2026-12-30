import type { RouteHintOutput } from "@scry/api/model";
import { cn } from "cn";
import { formatPercent } from "#/components/charts/format";
import { HarnessMark } from "#/components/ui/harness-mark";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Status } from "#/components/ui/status";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { harnessName } from "#/lib/harness";
import {
  PACE_TONE,
  loginMeters,
  nominalWindowStartMs,
  paceState,
  quotaRowLevel,
  weekdayClock,
} from "./quota-data";
import { WindowTiming } from "./window-timing";
import { UsedMeter } from "./used-meter";
import type { LoginMeters, WindowMeter } from "./quota-data";

interface QuotaRowsProps {
  hint: RouteHintOutput;
  /** When the hint was read, which its windows are judged as of. */
  nowMs: number;
}

/**
 * Every window of every login (`loginMeters`) as one row: the login (its harness's logo, and its
 * account when the harness has several) on its first window's row, the window, a thin meter of the
 * share used with a tick at even pace and the projection to the reset faint after it, or "no used
 * share in the reading" where the reading has none, the share, its pace state, and when it opened
 * and resets. A window used up tints its row red, one ahead of pace amber
 * (web/DESIGN.md "Colour"). Unsorted: a login's windows stay together under its logo.
 */
export function QuotaRows({ hint, nowMs }: QuotaRowsProps) {
  const logins = loginMeters(hint, nowMs);
  return (
    // Every column but Used sizes to its content, and Used's bar takes the width left, so the
    // table spans its panel with its last column on the right content edge and no gap between.
    <Table aria-label="Quota windows" size="xs" density="responsive" fold="last-two">
      <TableHeader>
        <TableRow>
          <TableHead>Window</TableHead>
          <TableHead isFill className="min-w-28">
            Used
          </TableHead>
          <TableHead className="@max-[23rem]:hidden">Pace</TableHead>
          <TableHead className="@max-xl:hidden">Opened</TableHead>
          <TableHead>
            <span className="block @max-[31rem]:text-right">Resets</span>
          </TableHead>

          <TableHead>Outlook</TableHead>
          <TableHead variant="numeric">At reset</TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {logins.flatMap((login) =>
          login.windows.map((meter, index) => (
            <QuotaRow
              key={`${login.id}/${meter.window}`}
              login={login}
              isFirst={index === 0}
              isShared={logins.filter((other) => other.harness === login.harness).length > 1}
              meter={meter}
              nowMs={nowMs}
            />
          )),
        )}
      </TableBody>
    </Table>
  );
}

function QuotaRow({
  login,
  isFirst,
  isShared,
  meter,
  nowMs,
}: {
  login: LoginMeters;
  isFirst: boolean;
  isShared: boolean;
  meter: WindowMeter;
  nowMs: number;
}) {
  const { share } = meter;
  const state = share === null ? null : paceState(meter, share.usedPercent);
  const resetsAt = meter.tightness.resets_at;
  const resetMs = resetsAt === null ? null : Date.parse(resetsAt);
  const openedMs = nominalWindowStartMs(meter.window, resetsAt);
  const name = `${harnessName(login.harness)}${isShared ? ` (${login.name})` : ""} ${meter.label}`;
  const level = quotaRowLevel(state);
  const isProjectedHigher = share !== null && share.projectedPercent > share.usedPercent;
  return (
    <TableRow tabIndex={-1} {...(level === undefined ? {} : { level })}>
      <TableCell>
        <span className="flex min-w-0 items-center gap-3 @max-[26rem]:gap-1.5">
          {/* The logo's box holds its place on a login's later rows, so the windows line up. */}
          <span className="flex w-3.5 shrink-0">
            {isFirst ? (
              <HarnessMark harness={login.harness} />
            ) : (
              <span className="sr-only">{harnessName(login.harness)}: </span>
            )}
          </span>
          <span className="shrink-0 text-sm text-foreground">{meter.label}</span>
          {isShared && (
            <TruncatedText
              className={cn(
                "max-w-36 text-muted-foreground @max-xl:max-w-14",
                !isFirst && "sr-only",
              )}
            >
              {login.name}
            </TruncatedText>
          )}
        </span>
      </TableCell>
      {share === null ? (
        <TableCell tone="muted">
          <TruncatedText>{meter.outlook}</TruncatedText>
        </TableCell>
      ) : (
        // A chart cell: its meter carries the share, so the row's tint leaves it.
        <TableCell variant="chart">
          <UsedMeter name={name} meter={meter} share={share} state={state} />
        </TableCell>
      )}
      <TableCell className="@max-[23rem]:hidden" tone={state === null ? "muted" : PACE_TONE[state]}>
        {state ?? "pace unknown"}
      </TableCell>
      <TableCell tone="muted" className="@max-xl:hidden">
        {openedMs === null ? "unknown" : weekdayClock.format(openedMs)}
      </TableCell>
      <TableCell>
        <WindowTiming
          weekdayClock={weekdayClock}
          name={name}
          meter={meter}
          openedMs={openedMs}
          resetMs={resetMs}
          nowMs={nowMs}
        />
      </TableCell>

      <TableCell className="max-w-64">
        {/* The pace column already says "used up", and the used column a missing share. */}
        {meter.isOutBeforeReset && meter.tightness.kind !== "used_up" ? (
          <Status level="critical" size="xs" label={meter.outlook} />
        ) : (
          <TruncatedText className="text-muted-foreground">
            {meter.tightness.kind === "used_up" || share === null ? "" : meter.outlook}
          </TruncatedText>
        )}
      </TableCell>
      <TableCell variant="numeric" tone="foreground">
        {isProjectedHigher ? formatPercent(share.projectedPercent) : ""}
      </TableCell>
    </TableRow>
  );
}
