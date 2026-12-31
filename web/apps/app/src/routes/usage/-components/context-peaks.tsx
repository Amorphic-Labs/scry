import { SessionName } from "#/components/session-name";
import { givenName, parallelSessionNames, sessionName } from "#/lib/session-name";
import { cn } from "cn";
import { TruncatedText } from "#/components/ui/truncated-text";
import { getGetSessionQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import { useQueries, useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { formatValue } from "#/components/charts/format";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import { ROW_LINK, Table, TableBody, TableCell, TableRow } from "#/components/ui/table";
import { ContextCapsule } from "#/components/viz/context-capsule";
import { useHasShown } from "#/lib/has-shown";
import type { TimeWindow } from "#/lib/time-range";
import { stateOf } from "./panel-state";
import { contextPeaksOptions } from "./token-queries";
import { contextPeaks } from "./usage-data";
import type { SessionCount } from "./usage-data";

/** The share of its window a session's prompt filled that the panel lists it at. */
const LISTED_PERCENT = 75;

/** A count from the page of the fullest sessions: "12", or "1,000+" when it may go on. */
function countText({ count, isAtLeast }: SessionCount): string {
  return `${formatValue(count, "count")}${isAtLeast ? "+" : ""}`;
}

interface ContextPeaksPanelProps {
  timeWindow: TimeWindow;
  nowMs: number;
  emptyMessage: string;
  isPageStale: boolean;
}

/**
 * The range's sessions by the largest share of their context window one call's prompt filled: how
 * many passed 90% and 75% in the header, and the fullest of those past 75% by title, each linking
 * to its session; a range with none says so. It reads once it shows.
 */
/** Why the panel is empty once its read answered: no session at all, or none past 75%. */
function quietMessageOf(
  sessionCount: number | null,
  listedCount: number,
  emptyMessage: string,
): string | null {
  if (sessionCount === null) return null;
  if (sessionCount === 0) return emptyMessage;
  return listedCount === 0 ? "No session filled 75% of its context window." : null;
}

export function ContextPeaksPanel({
  timeWindow,
  nowMs,
  emptyMessage,
  isPageStale,
}: ContextPeaksPanelProps) {
  const [ref, hasShown] = useHasShown();
  const read = useQuery({ ...contextPeaksOptions(timeWindow, nowMs), enabled: hasShown });
  const peaks = read.data === undefined ? null : contextPeaks(read.data.data);
  const listed = (peaks?.sessions ?? []).filter(
    (session) => session.sharePercent >= LISTED_PERCENT,
  );
  // Each listed session's title and harness, which the peaks read doesn't carry.
  const details = useQueries({
    queries: listed.map((session) => ({
      ...getGetSessionQueryOptions(session.sessionId),
      staleTime: Infinity,
    })),
  });
  const parallel = parallelSessionNames(
    details.flatMap(({ data }) => (data === undefined ? [] : [data.data])),
  );
  const state = stateOf([read], {
    emptyMessage: quietMessageOf(peaks?.sessions.length ?? null, listed.length, emptyMessage),
    isPageStale,
  });
  return (
    <Panel
      ref={ref}
      title="Context peaks"
      info={
        <InfoTip label="About context peaks">
          Sessions by the largest share of their context window one call&apos;s prompt filled. The
          fullest past 75% are listed.
        </InfoTip>
      }
      {...(peaks !== null && {
        context: (
          <span>
            <span className="text-foreground tabular-nums">{countText(peaks.pastNinety)}</span> past
            90% ·{" "}
            <span className="text-foreground tabular-nums">
              {countText(peaks.pastThreeQuarters)}
            </span>{" "}
            past 75%
          </span>
        ),
      })}
      body="flush"
      emptySize="compact"
      // One row in the 44px a quiet range's message takes.
      skeleton={
        <div className="py-1.5">
          <SkeletonRows rows={1} />
        </div>
      }
      state={state}
    >
      {listed.length > 0 && (
        <Table className="table-fixed" aria-label="Fullest sessions">
          <TableBody>
            {listed.map((session, index) => {
              const detail = details[index]?.data?.data.session;
              const title =
                detail === undefined
                  ? `Session ${index + 1}`
                  : (parallel.get(detail.id) ?? sessionName(detail));
              return (
                <TableRow key={session.sessionId}>
                  <TableCell className="max-w-0">
                    <Link
                      to="/sessions/$sessionId"
                      params={{ sessionId: session.sessionId }}
                      className={cn(ROW_LINK, "flex min-w-0 items-center gap-2")}
                    >
                      {detail !== undefined && <HarnessMark harness={detail.harness} />}
                      <TruncatedText
                        {...(detail === undefined || givenName(detail) === null
                          ? { tip: session.sessionId }
                          : {})}
                      >
                        <SessionName
                          isPrompt={detail !== undefined && detail.first_prompt !== null}
                        >
                          {title}
                        </SessionName>
                      </TruncatedText>
                    </Link>
                  </TableCell>
                  <TableCell variant="numeric" className="w-36">
                    <ContextCapsule
                      fillPercent={session.sharePercent}
                      label={`${title}'s context peak`}
                    />
                  </TableCell>
                </TableRow>
              );
            })}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}
