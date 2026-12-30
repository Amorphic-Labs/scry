import { SessionName } from "#/components/session-name";
import { givenName, parallelSessionNames, sessionName } from "#/lib/session-name";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { HarnessMark } from "#/components/ui/harness-mark";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Panel } from "#/components/ui/panel";
import { useHasShown } from "#/lib/has-shown";
import { useImportingMessage } from "#/lib/history-import";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { queryPanelState } from "#/lib/query-panel-state";
import type { TimeWindow } from "#/lib/time-range";
import { PullRequestLinks } from "#/routes/sessions/-components/pull-request-links";
import { sessionState } from "#/routes/sessions/-components/session-list";
import { SessionStatus } from "#/routes/sessions/-components/session-status";
import { SpendAmount } from "#/components/spend-amount";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { homeSessionsOptions, HOME_SESSION_ROW_COUNT } from "./home-queries";

interface RecentBlockProps {
  timeWindow: TimeWindow;
  nowMs: number;
}

/** The newest root sessions that started in the range, to get back into work. */
export function RecentBlock({ timeWindow, nowMs }: RecentBlockProps) {
  const [ref, hasShown] = useHasShown();
  const sessions = useQuery({
    ...homeSessionsOptions(timeWindow, nowMs, "recent"),
    enabled: hasShown,
  });
  const importing = useImportingMessage();
  const rows = sessions.data?.data.items ?? null;
  const parallel = parallelSessionNames(rows ?? []);
  return (
    <Panel
      ref={ref}
      title="Recent sessions"
      state={queryPanelState(
        sessions,
        rows !== null && rows.length === 0
          ? (importing ?? "No sessions started in this range")
          : null,
      )}
      emptySize="compact"
      skeleton={<HeadedSkeleton rows={HOME_SESSION_ROW_COUNT} />}
      body="flush"
      actions={
        <Link
          to="/sessions"
          className="text-xs whitespace-nowrap text-muted-foreground hover:text-foreground"
        >
          All sessions
        </Link>
      }
    >
      {rows !== null && rows.length > 0 && (
        <Table>
          <TableHeader>
            <TableRow>
              <TableHead>Status</TableHead>
              <TableHead isFill>Session</TableHead>
              <TableHead className="max-sm:hidden">Pull requests</TableHead>
              <TableHead variant="numeric">Spend</TableHead>
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map(({ session, tree }) => (
              // The title's link covers the row, so a click anywhere on it opens the session.
              <TableRow key={session.id} className="pointer-coarse:h-11">
                <TableCell size="xs">
                  <SessionStatus state={sessionState(session, sessions.dataUpdatedAt)} />
                </TableCell>
                <TableCell>
                  <span className="flex min-w-0 items-center gap-3">
                    <HarnessMark harness={session.harness} />
                    <TruncatedText
                      render={<Link to="/sessions/$sessionId" params={{ sessionId: session.id }} />}
                      variant="row-link"
                      className="shrink"
                      {...(givenName(session) === null ? { tip: session.id } : {})}
                    >
                      <SessionName isPrompt={session.first_prompt !== null}>
                        {parallel.get(session.id) ?? sessionName(session)}
                      </SessionName>
                    </TruncatedText>
                  </span>
                </TableCell>
                <TableCell className="max-sm:hidden">
                  {/* Raised over the row's link, so each pull request opens itself. */}
                  <span className="relative z-1 flex items-center overflow-hidden">
                    <PullRequestLinks artifacts={session.artifacts} variant="row" />
                  </span>
                </TableCell>
                <TableCell variant="numeric">
                  <SpendAmount
                    cost={tree.cost_estimated_nano_usd}
                    unpricedLineCount={tree.unpriced_line_count}
                  />
                </TableCell>
              </TableRow>
            ))}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}
