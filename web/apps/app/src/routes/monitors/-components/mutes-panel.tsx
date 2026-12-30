import { cn } from "cn";
import {
  getInboxQueryKey,
  getListMutesQueryKey,
  getUnmuteMutationKey,
  useListMutes,
  useUnmute,
} from "@scry/api/endpoints/attention/attention";
import { UnmuteParams } from "@scry/api/model";
import type { InboxSubjectOutput, MonitorOutput } from "@scry/api/model";
import { useQueryClient } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import InfinityIcon from "lucide-react/icons/infinity";
import XIcon from "lucide-react/icons/x";
import { z } from "zod";
import { formatAxisMoment } from "#/components/charts/format";
import { Button } from "#/components/ui/button";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { CardRow, CardTitle } from "#/components/ui/hover-card";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Panel } from "#/components/ui/panel";
import { TimeTrack } from "#/components/trace/time-track";
import { DAY_MS } from "#/lib/time-range";
import { timeShare } from "#/lib/time-cursor";
import { Status } from "#/components/ui/status";
import {
  ROW_LINK,
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { useChangeStatus } from "./change-status";
import { SkeletonRows } from "#/components/ui/skeleton";
import { sentenceCase, subjectLabel } from "#/lib/inbox";
import { queryPanelState } from "#/lib/query-panel-state";
import type { SpanStyle } from "#/lib/css-var-style";

/** What every unmute's variables hold: the mute it lifts. */
const unmuteSchema = z.object({ params: UnmuteParams });

/** A mute's subject as one string: an MCP server and a skill can share a name, so both fields. */
function subjectKey(subject: InboxSubjectOutput): string {
  return `${subject.kind}:${subject.id}`;
}

interface MutesPanelProps {
  /** The tenant's monitors, which name a monitor's mute; empty while they load. */
  monitors: readonly MonitorOutput[];
}

/**
 * The mutes in force: what each mutes, since when and until when, each lifted in place. Muted
 * items leave "Needs you" and "Everything else" and show under "All".
 */
export function MutesPanel({ monitors }: MutesPanelProps) {
  const queryClient = useQueryClient();
  const mutes = useListMutes({ query: { refetchInterval: 30_000 } });
  // The inbox shows each mute, so lifting one refetches it too.
  const unmute = useUnmute({
    mutation: {
      onSuccess: () =>
        Promise.all(
          [getListMutesQueryKey(), getInboxQueryKey()].map((queryKey) =>
            queryClient.invalidateQueries({ queryKey }),
          ),
        ),
    },
  });
  const unmutes = useChangeStatus([getUnmuteMutationKey()], (variables) =>
    subjectKey(unmuteSchema.parse(variables).params),
  );
  const list = mutes.data?.data.mutes ?? [];
  const monitorNames = new Map(monitors.map((monitor) => [monitor.id, monitor.name]));
  return (
    <Panel
      title="Mutes"
      {...(mutes.data === undefined ? {} : { sub: `${list.length} active` })}
      body="flush"
      emptySize="compact"
      // Usually nothing is muted: the compact empty line's height.
      skeleton={
        <div className="py-2.5">
          <SkeletonRows rows={1} />
        </div>
      }
      state={queryPanelState(
        mutes,
        list.length === 0 ? "Nothing is muted; mute an alert from its sheet." : null,
      )}
    >
      {unmutes.failure !== null && (
        <p role="alert" className="px-5 pb-4 text-xs">
          <Status level="critical" label={`Couldn't unmute: ${unmutes.failure}`} />
        </p>
      )}
      <Table scroll="page">
        <TableHeader>
          <TableRow>
            <TableHead className="hidden sm:table-cell">Subject</TableHead>
            {/* Every column is as wide as its content, the span's track a fixed width; Name fills the rest. */}
            <TableHead isFill>Name</TableHead>
            <TableHead>Until</TableHead>
            <TableHead variant="numeric" className="hidden sm:table-cell">
              Since
            </TableHead>
            <TableHead className="hidden w-60 md:table-cell">
              <span className="sr-only">Span, a week back to a week ahead</span>
              <span aria-hidden="true" className="flex justify-between text-2xs font-normal">
                <span>7 d ago</span>
                <span>now</span>
                <span>in 7 d</span>
              </span>
            </TableHead>
            <TableHead>
              <span className="sr-only">Unmute</span>
            </TableHead>
          </TableRow>
        </TableHeader>
        <TableBody>
          {list.map((mute) => {
            const key = subjectKey(mute.subject);
            const noun = subjectLabel(mute.subject).noun;
            const name = subjectName(mute.subject, monitorNames);
            return (
              <TableRow key={key}>
                <TableCell className="hidden sm:table-cell">
                  <span className="text-fg-1">{sentenceCase(noun)}</span>
                </TableCell>
                <TableCell>
                  <TruncatedText className="max-w-64">
                    <span className="text-muted-foreground sm:hidden">{sentenceCase(noun)}: </span>
                    <SubjectName subject={mute.subject} name={name} />
                  </TruncatedText>
                </TableCell>
                <TableCell>
                  <span className="inline-flex items-center gap-1.5 text-xs text-fg-1">
                    {mute.muted_until === null ? (
                      <>
                        <InfinityIcon aria-hidden="true" className="size-3.5" />
                        For good
                      </>
                    ) : (
                      moment(mute.muted_until, mutes.dataUpdatedAt)
                    )}
                  </span>
                </TableCell>
                <TableCell variant="numeric" className="hidden sm:table-cell">
                  {moment(mute.muted_at, mutes.dataUpdatedAt)}
                </TableCell>
                <TableCell variant="chart" className="hidden md:table-cell">
                  {/* The span reads its own start and end on hover. */}
                  <Tooltip>
                    <TooltipTrigger render={<span />} className="block">
                      <MuteSpan
                        fromMs={Date.parse(mute.muted_at)}
                        untilMs={mute.muted_until === null ? null : Date.parse(mute.muted_until)}
                        nowMs={mutes.dataUpdatedAt}
                      />
                    </TooltipTrigger>
                    <TooltipContent>
                      <CardTitle>{name}</CardTitle>
                      <CardRow name="Muted">{moment(mute.muted_at, mutes.dataUpdatedAt)}</CardRow>
                      <CardRow name="Lifts">
                        {mute.muted_until === null
                          ? "Never, muted for good"
                          : moment(mute.muted_until, mutes.dataUpdatedAt)}
                      </CardRow>
                    </TooltipContent>
                  </Tooltip>
                </TableCell>
                {/* oxlint-disable-next-line jsx-a11y/control-has-associated-label -- the icon button's name is its aria-label, set through the trigger's render prop */}
                <TableCell>
                  <Tooltip>
                    <TooltipTrigger
                      render={
                        <Button
                          size="icon-sm"
                          variant="ghost"
                          aria-label={`Unmute ${noun} ${name}`}
                          loading={unmutes.savingSubjects.has(key)}
                          onClick={() => {
                            unmute.mutate({ params: mute.subject });
                          }}
                        />
                      }
                    >
                      <XIcon aria-hidden="true" data-icon="inline-start" />
                    </TooltipTrigger>
                    <TooltipContent>Unmute</TooltipContent>
                  </Tooltip>
                </TableCell>
              </TableRow>
            );
          })}
        </TableBody>
      </Table>
    </Panel>
  );
}

/**
 * A time as a time axis names a moment, by its distance from `nowMs`: "29 Thu, 01:00" within two
 * weeks, "Oct 29, 01:00" past them, as a mute for good can be.
 */
function moment(iso: string, nowMs: number): string {
  const timeMs = Date.parse(iso);
  return formatAxisMoment(timeMs, Math.abs(nowMs - timeMs));
}

/** What a mute mutes, by its own name: a monitor's name, a session's id, a tool's name. */
function subjectName(
  subject: InboxSubjectOutput,
  monitorNames: ReadonlyMap<string, string>,
): string {
  if (subject.kind === "monitor") return monitorNames.get(subject.id) ?? subject.id;
  if (subject.kind === "session") return subject.id.slice(0, 12);
  return subjectLabel(subject).name ?? subject.id;
}

interface SubjectNameProps {
  subject: InboxSubjectOutput;
  /** Its name, from `subjectName`. */
  name: string;
}

/** A mute's name: a session's links to it, and an id that names its subject alone reads mono. */
function SubjectName({ subject, name }: SubjectNameProps) {
  if (subject.kind === "session") {
    return (
      <Link
        from="/monitors/"
        to="/sessions/$sessionId"
        params={{ sessionId: subject.id }}
        className={cn(ROW_LINK, "font-mono text-xs underline-offset-2 hover:underline")}
      >
        {name}
      </Link>
    );
  }
  const isIdOnly = subject.kind !== "monitor" && subjectLabel(subject).name === null;
  return isIdOnly ? <span className="font-mono text-xs">{name}</span> : <>{name}</>;
}

// The mutes' span reaches a week either side of now.
const MUTE_REACH_MS = 7 * DAY_MS;

/**
 * A mute as a span on a ruler a week either side of now: from when it was set to when it lifts, or
 * on past the edge for a mute that holds for good.
 */
function MuteSpan({
  fromMs,
  untilMs,
  nowMs,
}: {
  fromMs: number;
  untilMs: number | null;
  nowMs: number;
}) {
  const startMs = nowMs - MUTE_REACH_MS;
  const endMs = nowMs + MUTE_REACH_MS;
  const left = timeShare(fromMs, startMs, endMs);
  const right = untilMs === null ? 1 : timeShare(untilMs, startMs, endMs);
  const style: SpanStyle = {
    "--x": `${String(left * 100)}%`,
    "--w": `max(3px, ${String((right - left) * 100)}%)`,
  };
  return (
    <TimeTrack span={{ startMs, durationMs: endMs - startMs }} className="h-4">
      <span aria-hidden="true" className="absolute inset-y-0 left-1/2 w-px bg-axis" />
      <span
        aria-hidden="true"
        className={cn(
          "absolute inset-y-1 left-(--x) w-(--w) rounded-xs bg-fg-3",
          untilMs === null && "rounded-r-none hatch-indefinite",
        )}
        style={style}
      />
    </TimeTrack>
  );
}
