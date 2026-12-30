import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { failedPanel } from "#/lib/refresh-failure";
import { getToolContentQueryOptions } from "@scry/api/endpoints/sessions/sessions";
import type { CallContentOutput, ContentStateOutput, ErrorGroupOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { formatBytes, formatDateTime } from "#/components/charts/format";
import { ToolBody } from "#/components/tool-content/tool-body";
import { shellStageText } from "#/lib/shell-stage";

/** What the shell parse's status says of the stages it found. */
const PARSE_WORDS = {
  clean: "Programs",
  recovered: "Programs, partly parsed",
  fatal: "Programs, parse failed",
  panicked: "Programs, parse failed",
} as const satisfies Record<NonNullable<CallContentOutput["shell"]>["parse_status"], string>;

interface RepresentativeFailureProps {
  group: ErrorGroupOutput;
  timeZone: string;
}

interface RecordedFailureProps {
  group: ErrorGroupOutput;
}

/**
 * A group's representative failure, shown as its example: a link to its session and, for a recorded tool call, its input
 * and result. Rendered only for an opened group, so no content is read for the others.
 */
export function RepresentativeFailure({ group, timeZone }: RepresentativeFailureProps) {
  const occurrence = group.representative;
  // No fill or frame of its own: the group's row above and the indent under its title set it apart.
  return (
    <section aria-label="Representative failure" className="min-w-0">
      <header className="flex flex-wrap items-center gap-x-3 gap-y-1 py-1 text-xs">
        <strong className="font-medium text-fg-1">Example failure</strong>
        <time dateTime={group.last_seen_at} className="text-muted-foreground tabular-nums">
          {formatDateTime(Date.parse(group.last_seen_at), timeZone)}
        </time>
        {/* The failure's own record, to find it in Query. */}
        <span className="min-w-0 font-mono wrap-anywhere text-muted-foreground">
          {occurrence.event_id}
        </span>
        <Link
          to="/sessions/$sessionId"
          params={{ sessionId: occurrence.session_id }}
          className="ml-auto text-primary hover:underline"
        >
          Open session
        </Link>
      </header>
      {/* Only a group whose representative call was recorded has an input and result to read. */}
      {group.representative_tool !== null && <RecordedFailure group={group} />}
    </section>
  );
}

/** The recorded call's failed read as the error row shows it, the raw detail in its tooltip. */
function recordedError(query: Parameters<typeof failedPanel>[0]) {
  const { message, detail, lastGoodTime, onRetry } = failedPanel(query);
  return { message, detail: detail ?? null, lastGoodTime, onRetry };
}

/** The representative tool call's recorded content, read when it renders. */
function RecordedFailure({ group }: RecordedFailureProps) {
  const occurrence = group.representative;
  const query = useQuery(getToolContentQueryOptions(occurrence.session_id, occurrence.event_id));
  let statusContent: ReactNode;
  switch (query.status) {
    case "pending":
      statusContent = (
        // The recorded call's frame: its heading's line, then its input's block.
        <output className="flex flex-col gap-2 pt-3">
          <span className="sr-only">Loading the recorded call</span>
          <Skeleton aria-hidden="true" className="h-3 w-40" />
          <Skeleton aria-hidden="true" className="h-16" />
        </output>
      );
      break;
    case "error":
      statusContent = (
        // Out to the cell's edge, so its icon sits on the detail's text line.
        <div className="-mx-5">
          <PanelError {...recordedError(query)} />
        </div>
      );
      break;
    case "success":
      statusContent = null;
      break;
  }
  return (
    <>
      {statusContent}
      {query.data !== undefined && (
        <>
          <RecordedCall call={query.data.data.call} isParent={false} />
          {query.data.data.parent_context !== null && (
            <RecordedCall call={query.data.data.parent_context} isParent />
          )}
        </>
      )}
    </>
  );
}

function RecordedCall({ call, isParent }: { call: CallContentOutput; isParent: boolean }) {
  return (
    // Spacing, not rules, parts the input from the result: they are one call.
    <div className="min-w-0 pt-2">
      <h3 className="py-1 text-xs font-medium text-fg-1">
        {isParent ? "Parent call" : "Input"}: {call.tool.name}
        {isParent && (
          <span className="ml-2 font-mono font-normal text-muted-foreground">{call.call_id}</span>
        )}
      </h3>
      {isParent && (
        <p className="pb-2 text-xs text-muted-foreground">
          The call that started this one; its input, not this call&apos;s command.
        </p>
      )}
      {call.input.kind === "unavailable" && (
        <p className="pb-2 text-xs text-muted-foreground">No input recorded.</p>
      )}
      {call.shell !== null && (
        // The parsed stages name each program and subcommand, never their arguments.
        <p className="pb-2 text-xs text-muted-foreground">
          {PARSE_WORDS[call.shell.parse_status]}:{" "}
          <span className="font-mono text-fg-1">
            {call.shell.stages
              .map((stage) => (stage === null ? "unknown" : shellStageText(stage)))
              .join(" | ")}
          </span>
        </p>
      )}
      <ContentCell cell={call.input} call={call} kind="input" />
      <h4 className="pt-2 pb-1 text-xs font-medium text-fg-1">Result</h4>
      <ContentCell cell={call.result} call={call} kind="result" />
    </div>
  );
}

function ContentCell({
  cell,
  call,
  kind,
}: {
  cell: ContentStateOutput;
  call: CallContentOutput;
  kind: "input" | "result";
}) {
  if (cell.kind === "unavailable")
    return kind === "result" ? (
      <p className="pb-2 text-xs text-muted-foreground">No result recorded.</p>
    ) : null;
  if (cell.kind === "too_large")
    return (
      <p className="pb-2 text-xs text-muted-foreground">
        The {kind} is {formatBytes(cell.bytes)}, over the 1 MiB display limit.
      </p>
    );
  return (
    <ToolBody
      tool={call.tool}
      kind={kind}
      code={cell.text}
      isTitled={kind === "result"}
      source={{
        sessionId: cell.source.session_id,
        source: cell.source.source,
        id: cell.source.id,
        revision: cell.source.revision,
      }}
    />
  );
}
