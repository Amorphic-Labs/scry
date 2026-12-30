import type { ErrorGroupListOutput, ErrorGroupOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Fragment, useState } from "react";
import { formatCount, formatDateTime } from "#/components/charts/format";
import { TreeRow } from "#/components/ui/tree-row";
import { TruncatedText } from "#/components/ui/truncated-text";
import { HarnessMark } from "#/components/ui/harness-mark";
import { InfoTip, WarningTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import { ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { harnessName } from "#/lib/harness";
import type { Harness } from "#/lib/harness";
import { queryPanelState } from "#/lib/query-panel-state";
import type { TimeWindow } from "#/lib/time-range";
import { useHasShown } from "#/lib/has-shown";
import { errorGroupsOptions } from "#/lib/error-group-queries";
import { RepresentativeFailure } from "./representative-failure";

/** Which groups the panel lists: those worth acting on, or every one. */
const SCOPES = [
  { value: "actionable", label: "Actionable" },
  { value: "all", label: "All" },
] as const;

type Scope = (typeof SCOPES)[number]["value"];

/** The table's columns: what each heads, and its width. */
const COLUMNS = [
  { label: "Error group", className: "w-full" },
  { label: "Failures", className: "w-20 max-sm:w-18" },
  { label: "Sessions", className: "w-20 max-sm:w-18" },
  { label: "Most in a session", className: "w-32 max-sm:hidden" },
  { label: "Last seen", className: "w-28 max-sm:hidden" },
] as const;

/** Where a group's failures come from, as its detail line names them. */
function sourceWords(group: ErrorGroupOutput): string[] {
  const { failure } = group;
  switch (failure.kind) {
    case "tool_call":
      return [
        failure.tool ?? "Unknown tool",
        ...(failure.program === null
          ? []
          : [[failure.program, failure.subcommand].filter((word) => word !== null).join(" ")]),
      ];
    case "request":
      return ["Model request"];
    case "hook_run":
      return [failure.hook_event === null ? "Hook" : `${failure.hook_event} hook`];
    default: {
      const unknown: never = failure;
      throw new Error(`cannot name failure ${JSON.stringify(unknown)}`);
    }
  }
}

/** The harness refusal rule that makes the group, or null when it isn't a refusal's. */
function refusalRuleOf(group: ErrorGroupOutput): string | null {
  return group.failure.kind === "tool_call" ? group.failure.refusal_rule : null;
}

/**
 * The probes left out of the groups in words, such as "207 expected exits from grep, rg, diff and
 * 7 more not counted"; null when there are none.
 */
function probeNote(probes: ErrorGroupListOutput["probe_totals"]): string | null {
  if (probes.length === 0) return null;
  const total = probes.reduce((sum, probe) => sum + probe.failure_count, 0);
  const names = [
    ...new Set(
      probes.map((probe) =>
        [probe.program, probe.subcommand].filter((word) => word !== null).join(" "),
      ),
    ),
  ];
  const shown = names.slice(0, 3).join(", ");
  const more = names.length > 3 ? ` and ${names.length - 3} more` : "";
  return `${formatCount(total)} expected ${total === 1 ? "exit" : "exits"} from ${shown}${more} not counted`;
}

interface ErrorGroupsPanelProps {
  timeWindow: TimeWindow;
  /** The instant the loader picked the range at, so the panel reads the key it prefetched. */
  nowMs: number;
  /** The page's harness scope; the groups of other harnesses are left out. */
  harness: Harness | undefined;
  /** The zone the times read in. */
  timeZone: string;
  /** The range in words, such as "last 7 days". */
  range: string;
}

/**
 * The range's failures grouped by what failed, the most recently seen first: the actionable ones,
 * or every one. A row opens an example failure under it; a note counts the probes, whose
 * exits mean "no match", left out of the groups.
 */
export function ErrorGroupsPanel({
  timeWindow,
  nowMs,
  harness,
  timeZone,
  range,
}: ErrorGroupsPanelProps) {
  const [scope, setScope] = useState<Scope>("actionable");
  const [openedId, setOpenedId] = useState<string | null>(null);
  const [ref, hasShown] = useHasShown();
  const query = useQuery({
    ...errorGroupsOptions(timeWindow, nowMs, { isActionable: scope === "actionable" }),
    enabled: hasShown,
  });
  const list = query.data?.data;
  // The API takes no harness, so the page's scope applies here; the most recently seen first, as
  // the API orders them, kept here for any source that doesn't.
  const groups = (list?.error_groups ?? [])
    .filter((group) => harness === undefined || group.harness === harness)
    .toSorted((a, b) => Date.parse(b.last_seen_at) - Date.parse(a.last_seen_at));
  const { visible, showAllState } = useRowLimit(groups, { view: scope });
  // The API cuts its list before the harness filter, so a filtered-out list may hide groups.
  const isCutByFilter = harness !== undefined && list?.is_truncated === true;
  let emptyMessage = `No request, tool call or hook failed in the ${range}`;
  if (isCutByFilter) {
    emptyMessage = `None of the most recently seen groups is ${harnessName(harness)}'s; the ${range} holds more than the list`;
  } else if (scope === "actionable") {
    emptyMessage = `No error group to act on in the ${range}`;
  }
  const state = queryPanelState(
    query,
    list !== undefined && groups.length === 0 ? emptyMessage : null,
  );
  // The probes are counted over every harness, so a harness scope leaves their note out.
  const probes = list === undefined || harness !== undefined ? null : probeNote(list.probe_totals);

  return (
    <Panel
      ref={ref}
      title="Error groups"
      subWidth="wide"
      {...(list === undefined
        ? {}
        : {
            sub: `${formatCount(groups.length)} ${groups.length === 1 ? "group" : "groups"}, last seen first`,
          })}
      {...(probes === null && list?.is_truncated !== true
        ? {}
        : {
            info: (
              <>
                {probes !== null && (
                  <InfoTip label="About the probes left out">
                    <p>{probes}: these programs exit non-zero for &ldquo;no match&rdquo;.</p>
                    {list?.probe_totals.map((probe) => (
                      <p key={`${probe.program} ${probe.subcommand ?? ""} ${probe.exit_code}`}>
                        {[probe.program, probe.subcommand]
                          .filter((word) => word !== null)
                          .join(" ")}{" "}
                        exit {probe.exit_code}:{" "}
                        <span className="tabular-nums">{formatCount(probe.failure_count)}</span>
                      </p>
                    ))}
                  </InfoTip>
                )}
                {list?.is_truncated === true && (
                  <WarningTip
                    message={`The list holds the ${formatCount(list.error_groups.length)} most recently seen groups; the range holds more, which it leaves out.`}
                  />
                )}
              </>
            ),
          })}
      actions={
        <ToggleGroup
          variant="segmented"
          size="sm"
          aria-label="Error groups to show"
          value={[scope]}
          onValueChange={([pressed]) => {
            const option = SCOPES.find((candidate) => candidate.value === pressed);
            if (option !== undefined) setScope(option.value);
          }}
        >
          {SCOPES.map((option) => (
            <ToggleGroupItem key={option.value} value={option.value}>
              {option.label}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
      }
      skeleton={
        <div aria-hidden="true">
          <div className="h-8" />
          <SkeletonRows rows={5} />
        </div>
      }
      state={state}
      emptySize="compact"
      body="flush"
    >
      <Table>
        <TableHeader>
          <TableRow>
            {COLUMNS.map((column, index) => (
              <TableHead
                key={column.label}
                className={column.className}
                {...(index === 0 ? {} : { variant: "numeric" as const })}
              >
                {column.label}
              </TableHead>
            ))}
          </TableRow>
        </TableHeader>
        <TableBody>
          {visible.map((group) => {
            const isOpen = openedId === group.id;
            const rule = refusalRuleOf(group);
            return (
              <Fragment key={group.id}>
                <TableRow
                  className="cursor-pointer"
                  onClick={() => {
                    setOpenedId(isOpen ? null : group.id);
                  }}
                >
                  <TableCell className="max-w-0">
                    {/* The shared tree row: the chevron's and the logo's fixed slots keep every
                        title at one x, its source a muted suffix; the row opens its example. */}
                    <TreeRow
                      depth={0}
                      isExpanded={isOpen}
                      onToggle={() => {
                        setOpenedId(isOpen ? null : group.id);
                      }}
                      toggleLabel={`${group.title}: ${isOpen ? "hide" : "show"} an example failure`}
                      icon={<HarnessMark harness={group.harness} />}
                    >
                      <TruncatedText
                        className="inline"
                        {...(group.message_template === null
                          ? {}
                          : { tip: group.message_template })}
                      >
                        {group.title}
                      </TruncatedText>
                      <span className="ml-2 text-xs text-muted-foreground max-sm:hidden">
                        {[
                          ...(rule === null ? [] : [`refusal rule ${rule}`]),
                          ...sourceWords(group),
                        ].join(" · ")}
                      </span>
                    </TreeRow>
                  </TableCell>
                  <TableCell variant="numeric">{formatCount(group.failure_count)}</TableCell>
                  <TableCell variant="numeric">{formatCount(group.session_count)}</TableCell>
                  <TableCell variant="numeric" className="max-sm:hidden">
                    {formatCount(group.max_in_session)}
                  </TableCell>
                  <TableCell variant="numeric" className="max-sm:hidden">
                    <time dateTime={group.last_seen_at}>
                      {formatDateTime(Date.parse(group.last_seen_at), timeZone)}
                    </time>
                  </TableCell>
                </TableRow>
                {isOpen && (
                  <TableRow>
                    <TableCell colSpan={COLUMNS.length} className="max-w-0 whitespace-normal">
                      {/* Under the title, past the chevron's and the icon's slots. */}
                      <div className="pb-4 pl-10">
                        <RepresentativeFailure group={group} timeZone={timeZone} />
                      </div>
                    </TableCell>
                  </TableRow>
                )}
              </Fragment>
            );
          })}
          {showAllState !== null && (
            <ShowAllRow columnCount={COLUMNS.length} noun="groups" {...showAllState} />
          )}
        </TableBody>
      </Table>
    </Panel>
  );
}
