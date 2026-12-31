import { SessionName } from "#/components/session-name";
import { givenName, parallelSessionNames, sessionName } from "#/lib/session-name";
import type { SessionListItemOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { NO_VALUE, formatCount } from "#/components/charts/format";
import { HarnessMark } from "#/components/ui/harness-mark";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow } from "#/components/ui/hover-card";
import { Panel } from "#/components/ui/panel";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { ContextCapsule } from "#/components/viz/context-capsule";
import { queryPanelState } from "#/lib/query-panel-state";
import { runningSessionsOptions } from "#/lib/running-sessions";
import { LiveDot } from "#/components/live-dot";
import { SpendAmount } from "#/components/spend-amount";
import { HeadedSkeleton } from "#/components/headed-skeleton";

// The rows Home lists before "All in Sessions" hands over.
const ROW_COUNT = 6;

/** The panel's sub line: how many sessions run. */
function runningSub(count: number): string {
  if (count === 0) return "Nothing is running";
  return count === 1 ? "1 session" : `${count} sessions`;
}

/** Each session running now, with how full its context got and what its tree has cost. */
export function RunningBlock() {
  // The headline polls this same list for the running count.
  const running = useQuery(runningSessionsOptions());
  const rows = running.data?.data.items.filter((row) => row.session.is_running) ?? null;
  const parallel = parallelSessionNames(rows ?? []);
  // Nothing running reads in the sub line, so a quiet Home spends one row on it: no empty
  // message, so the body stays empty.
  const state = queryPanelState(running, null);
  return (
    <Panel
      title="Running now"
      {...(rows === null
        ? {}
        : {
            sub: runningSub(rows.length),
          })}
      state={state}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={3} />}
      body="flush"
      {...(rows !== null && rows.length > ROW_COUNT
        ? {
            actions: (
              <Link to="/sessions" className="text-xs text-muted-foreground hover:text-foreground">
                All in Sessions
              </Link>
            ),
          }
        : {})}
    >
      {rows !== null && rows.length > 0 && (
        <Table density="responsive">
          <TableHeader>
            <TableRow>
              <TableHead isFill>Session</TableHead>
              {/* The capsule is a visual, so its column keeps a fixed width. */}
              <TableHead className="w-28 @max-[24rem]/table:hidden">Context peak</TableHead>
              <TableHead variant="numeric">Spend</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.slice(0, ROW_COUNT).map((row) => (
              <RunningRow
                key={row.session.id}
                row={row}
                name={parallel.get(row.session.id) ?? sessionName(row.session)}
              />
            ))}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}

function RunningRow({ row, name }: { row: SessionListItemOutput; name: string }) {
  const { session, tree } = row;
  const { context_peak_tokens: peak, context_window_tokens: windowTokens } = session;
  return (
    <TableRow>
      <TableCell>
        <span className="flex min-w-0 items-center gap-3 @max-lg/table:gap-1.5">
          <span className="flex w-3.5 shrink-0 justify-center @max-lg/table:hidden">
            <LiveDot />
          </span>
          <HarnessMark harness={session.harness} />
          <TruncatedText
            render={<Link to="/sessions/$sessionId" params={{ sessionId: session.id }} />}
            variant="row-link"
            className="shrink"
            {...(givenName(session) === null ? { tip: session.id } : {})}
          >
            <SessionName isPrompt={session.first_prompt !== null}>{name}</SessionName>
          </TruncatedText>
        </span>
      </TableCell>
      <TableCell variant="chart" className="@max-[24rem]/table:hidden">
        {peak === null || windowTokens === null || windowTokens === 0 ? (
          <span className="text-xs text-muted-foreground">
            {NO_VALUE}
            <span className="sr-only">no context reading yet</span>
          </span>
        ) : (
          <TruncatedText
            className="relative z-1 inline-block overflow-visible"
            tip={
              <>
                <CardRow name="Context peak">{formatCount(peak)} tokens</CardRow>
                <CardRow name="Of its window">{formatCount(windowTokens)} tokens</CardRow>
              </>
            }
          >
            <ContextCapsule fillPercent={(peak / windowTokens) * 100} label="Context peak" />
          </TruncatedText>
        )}
      </TableCell>
      <TableCell variant="numeric">
        <SpendAmount
          cost={tree.cost_estimated_nano_usd}
          unpricedLineCount={tree.unpriced_line_count}
        />
      </TableCell>
    </TableRow>
  );
}
