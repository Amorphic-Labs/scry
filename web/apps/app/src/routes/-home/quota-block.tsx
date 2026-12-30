import type { RouteHintOutput } from "@scry/api/model";
import { Link } from "@tanstack/react-router";
import { cn } from "cn";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { Fragment, useId, useState } from "react";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { HarnessLogo } from "#/components/ui/harness-logo";
import { Panel } from "#/components/ui/panel";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { useIsBelow } from "#/lib/breakpoints";
import { harnessName } from "#/lib/harness";
import { useHasShown } from "#/lib/has-shown";
import {
  PACE_TONE,
  loginMeters,
  nominalWindowStartMs,
  paceState,
  quotaRowLevel,
  quotaClocks,
} from "#/routes/usage/-components/quota-data";
import { WindowTiming } from "#/routes/usage/-components/window-timing";
import { UsedMeter } from "#/routes/usage/-components/used-meter";
import type { LoginMeters, QuotaClocks, WindowMeter } from "#/routes/usage/-components/quota-data";
import { quotaPanelState } from "#/routes/usage/-components/quota-now";
import { useCurrentQuota } from "#/routes/usage/-components/quota-queries";
import { QuotaWindowDetail } from "./quota-window-detail";

const COLUMN_COUNT = 5;

interface QuotaBlockProps {
  timeZone: string | undefined;
}

/** Every quota window of every login now, grouped by login with per-window lazy detail. */
export function QuotaBlock({ timeZone }: QuotaBlockProps) {
  const isNarrow = useIsBelow("lg");
  const [ref, hasShown] = useHasShown();
  const routeHint = useCurrentQuota({ isEnabled: !isNarrow || hasShown });
  const hint = routeHint.data?.data;
  return (
    <Panel
      ref={ref}
      title="Quota"
      sub="now"
      state={quotaPanelState(routeHint, hint)}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={4} />}
      body="flush"
      actions={
        <Link
          to="/usage"
          hash="quota"
          className="text-xs text-muted-foreground hover:text-foreground"
        >
          Usage
        </Link>
      }
    >
      {hint !== undefined && (
        <HomeQuotaTable
          clocks={quotaClocks(timeZone)}
          hint={hint}
          nowMs={routeHint.dataUpdatedAt}
        />
      )}
    </Panel>
  );
}

function HomeQuotaTable({
  clocks,
  hint,
  nowMs,
}: {
  clocks: QuotaClocks;
  hint: RouteHintOutput;
  nowMs: number;
}) {
  const logins = loginMeters(hint, nowMs, clocks.weekdayClock).filter(
    (login) => login.windows.length > 0,
  );
  const [expanded, setExpanded] = useState<ReadonlySet<string>>(() => new Set());

  const handleToggle = (key: string) => {
    setExpanded((previous) => {
      const next = new Set(previous);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      return next;
    });
  };

  return (
    <Table aria-label="Quota windows" size="xs" density="responsive">
      <TableHeader>
        <TableRow>
          <TableHead>Window</TableHead>
          <TableHead isFill className="min-w-24">
            Used
          </TableHead>
          <TableHead className="@max-[23rem]:hidden">Pace</TableHead>
          <TableHead className="@max-xl:hidden">Opened</TableHead>
          <TableHead>
            <span className="block @max-[31rem]:text-right">Resets</span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {logins.map((login) => (
          <Fragment key={login.id}>
            {/* Always show both harness and account label, even when only one account exists. */}
            <TableRow>
              <TableCell colSpan={COLUMN_COUNT} className="max-w-0">
                <span className="flex min-w-0 items-center gap-2">
                  {login.knownHarness !== null && (
                    <HarnessLogo harness={login.knownHarness} className="shrink-0" />
                  )}
                  <span className="shrink-0 font-medium text-foreground">
                    {harnessName(login.harness)}
                  </span>
                  <TruncatedText className="min-w-0 text-muted-foreground">
                    {login.name}
                  </TruncatedText>
                </span>
              </TableCell>
            </TableRow>
            {login.windows.map((meter) => {
              const rowKey = `${login.id}/${meter.window}`;
              return (
                <HomeQuotaWindowRow
                  clocks={clocks}
                  key={rowKey}
                  login={login}
                  meter={meter}
                  nowMs={nowMs}
                  isExpanded={expanded.has(rowKey)}
                  onToggle={() => handleToggle(rowKey)}
                />
              );
            })}
          </Fragment>
        ))}
      </TableBody>
    </Table>
  );
}

function HomeQuotaWindowRow({
  login,
  meter,
  clocks,
  nowMs,
  isExpanded,
  onToggle,
}: {
  login: LoginMeters;
  meter: WindowMeter;
  clocks: QuotaClocks;
  nowMs: number;
  isExpanded: boolean;
  onToggle: () => void;
}) {
  const detailId = useId();
  const { share } = meter;
  const state = share === null ? null : paceState(meter, share.usedPercent);
  const level = quotaRowLevel(state);
  const resetsAt = meter.tightness.resets_at;
  const resetMs = resetsAt === null ? null : Date.parse(resetsAt);
  const openedMs = nominalWindowStartMs(meter.window, resetsAt);
  const name = `${harnessName(login.harness)} (${login.name}) ${meter.label}`;
  const paceText = state ?? "pace unknown";

  return (
    <>
      <TableRow {...(level === undefined ? {} : { level })}>
        <TableCell>
          <button
            type="button"
            aria-expanded={isExpanded}
            aria-controls={detailId}
            aria-label={`${meter.label}, ${harnessName(login.harness)} ${login.name}`}
            onClick={onToggle}
            className={cn(ROW_LINK, "inline-flex items-center gap-1.5 text-left text-foreground")}
          >
            <ChevronRightIcon
              aria-hidden="true"
              className={cn("size-3.5 shrink-0 text-muted-foreground", isExpanded && "rotate-90")}
            />
            <span>{meter.label}</span>
          </button>
        </TableCell>
        {share === null ? (
          <TableCell tone="muted">
            <TruncatedText>{meter.outlook}</TruncatedText>
          </TableCell>
        ) : (
          <TableCell variant="chart">
            <UsedMeter name={name} meter={meter} share={share} state={state} />
          </TableCell>
        )}
        <TableCell
          className="@max-[23rem]:hidden"
          tone={state === null ? "muted" : PACE_TONE[state]}
        >
          {paceText}
        </TableCell>
        <TableCell tone="muted" className="@max-xl:hidden">
          {openedMs === null ? "unknown" : clocks.weekdayClock.format(openedMs)}
        </TableCell>
        <TableCell>
          <WindowTiming
            weekdayClock={clocks.weekdayClock}
            name={name}
            meter={meter}
            openedMs={openedMs}
            resetMs={resetMs}
            nowMs={nowMs}
          />
        </TableCell>
      </TableRow>
      {isExpanded && (
        <TableRow>
          <TableCell colSpan={COLUMN_COUNT} className="max-w-0 whitespace-normal">
            <div id={detailId} className="py-2">
              <QuotaWindowDetail
                clocks={clocks}
                login={login}
                meter={meter}
                nowMs={nowMs}
                paceText={paceText}
                openedMs={openedMs}
              />
            </div>
          </TableCell>
        </TableRow>
      )}
    </>
  );
}
