import { metricParamsLimitMax } from "@scry/api/model";
import type { MetricResponseOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Fragment, useRef, useState } from "react";
import { countOf, formatCount, formatShare, NO_VALUE } from "#/components/charts/format";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { ZoomSunburst } from "#/components/map/zoom-sunburst";
import { nodeAt, nodesOnPath, totalOf } from "#/components/map/zoom-treemap";
import type { MapNode } from "#/components/map/zoom-treemap";
import { Dialog, DialogContent, DialogTitle } from "#/components/ui/dialog";
import { CardDivider, CardRow } from "#/components/ui/hover-card";
import { Swatch } from "#/components/ui/swatch";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { ResetView } from "#/components/ui/reset-view";
import { Skeleton, SkeletonRows } from "#/components/ui/skeleton";
import type { Harness } from "#/lib/harness";
import { dimensionOf, metricPagesQueryOptions } from "#/lib/metric-pages";
import { pointValue } from "#/lib/metric-reads";
import { useHasShown } from "#/lib/has-shown";
import { queryPanelState } from "#/lib/query-panel-state";
import { windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { KINDS } from "./tool-kinds";
import { ROW_KINDS } from "./tool-queries";
import { OUTCOME_KEYS, OUTCOME_NAMES, outcomeOf } from "./tool-rows";
import type { OutcomeKey } from "./tool-rows";

// Succeeded takes the quietest grey that keeps 3:1 on the card, so the failures stand out of it:
// light's neutral-4 is 2.39:1, so light steps every grey one darker (Succeeded 3.57:1, No outcome
// 4.60:1, Cancelled 6.03:1; dark 3.69, 5.17 and 8.69:1).
const OUTCOME_FILLS = {
  succeeded: "light-dark(var(--neutral-3), var(--neutral-4))",
  failed: "var(--critical)",
  refused: "var(--warning)",
  cancelled: "var(--neutral-2)",
  unknown:
    "light-dark(color-mix(in srgb, var(--neutral-3) 50%, var(--neutral-2)), var(--neutral-3))",
} as const satisfies Record<OutcomeKey, string>;

/** The categorical scale the kinds take, largest first; past it, kinds share Other's grey. */
// Teal, orchid, raspberry and sky: hues away from the state colours (ok, warning, critical), the
// accent and the outcome greys, so no kind reads as an outcome. Nearest of those, by ΔE2000, light
// then dark: teal 20.9 (Succeeded) and 20.3 (ok), orchid 17.1 (cobalt) and 20.8 (primary), raspberry
// 21.7 and 24.1 (critical), sky 15.5 (Cancelled) and 19.2 (cobalt). On the card: 4.48 to 5.67:1
// light, 3.91 to 7.44:1 dark.
const KIND_FILLS = ["var(--kind-1)", "var(--kind-2)", "var(--kind-3)", "var(--kind-4)"];
const OTHER_FILL = "var(--neutral-3)";

// The legend's rows on the page, which its skeleton holds too; "+N more" opens every row.
const LEGEND_ROWS = 12;

// An outcome's and a program's arc ids, which no kind or tool id starts with.
const OUTCOME = "o:";
const PROGRAM = "p:";

/** The id of the leaf that counts `parentId`'s calls that ended as `outcome`. */
function outcomeLeafId(parentId: string, outcome: OutcomeKey): string {
  return `${OUTCOME}${parentId}:${outcome}`;
}

/** The outcome a leaf of `outcomeLeafId` counts, or null for any other arc. */
function outcomeKeyOf(id: string): OutcomeKey | null {
  return id.startsWith(OUTCOME)
    ? (OUTCOME_KEYS.find((key) => id.endsWith(`:${key}`)) ?? null)
    : null;
}

function callMapOptions(timeWindow: TimeWindow, nowMs: number, harness: Harness | undefined) {
  return windowQueryOptions(timeWindow, nowMs, (span) =>
    metricPagesQueryOptions("tools.calls", {
      ...span,
      group_by: ["kind", "tool", "status", "lead_program"],
      limit: metricParamsLimitMax,
      filter: harness === undefined ? [] : [`harness:${harness}`],
    }),
  );
}

/**
 * The calls of `response` as kinds, then tools, then outcomes, each leaf its call count; a shell
 * tool's calls go through their lead programs first, each with its own outcomes.
 */
export function callTree(response: MetricResponseOutput): MapNode {
  // Kind, then tool, then lead program (null for a call that isn't a shell call), then outcome.
  const kinds = new Map<string, Map<string, Map<string | null, Map<OutcomeKey, number>>>>();
  for (const series of response.series) {
    const kind = dimensionOf(response, series, "kind") ?? "builtin";
    const tool = dimensionOf(response, series, "tool") ?? "Unnamed";
    const program = dimensionOf(response, series, "lead_program");
    const outcome = outcomeOf(dimensionOf(response, series, "status"));
    const count = pointValue(response, series.points[0], "call_count") ?? 0;
    const tools = kinds.get(kind) ?? new Map<string, Map<string | null, Map<OutcomeKey, number>>>();
    const programs = tools.get(tool) ?? new Map<string | null, Map<OutcomeKey, number>>();
    const outcomes = programs.get(program) ?? new Map<OutcomeKey, number>();
    outcomes.set(outcome, (outcomes.get(outcome) ?? 0) + count);
    programs.set(program, outcomes);
    tools.set(tool, programs);
    kinds.set(kind, tools);
  }
  const outcomeLeaves = (parentId: string, outcomes: Map<OutcomeKey, number>): MapNode[] =>
    [...outcomes].map(([outcome, count]) => ({
      id: outcomeLeafId(parentId, outcome),
      label: OUTCOME_NAMES[outcome],
      value: count,
    }));
  return {
    id: "all",
    label: "Every call",
    value: 0,
    children: [...kinds].map(([kind, tools]) => ({
      id: kind,
      label: kindLabel(kind),
      value: 0,
      note: countOf(tools.size, "tool"),
      children: [...tools].map(([tool, programs]) => ({
        id: `${kind}:${tool}`,
        label: tool,
        value: 0,
        children: [...programs].flatMap(([program, outcomes]) =>
          program === null
            ? outcomeLeaves(`${kind}:${tool}`, outcomes)
            : [
                {
                  id: `${PROGRAM}${kind}:${tool}:${program}`,
                  label: program,
                  value: 0,
                  children: outcomeLeaves(`${kind}:${tool}:${program}`, outcomes),
                },
              ],
        ),
      })),
    })),
  };
}

/** The kind's name in the tools table, or the raw kind when the table has no row for it. */
function kindLabel(kind: string): string {
  const rowKind = ROW_KINDS.find((known) => known === kind);
  return rowKind === undefined ? kind : KINDS[rowKind].label;
}

/** Whether `node`'s parts are lead programs, as a shell tool's are. */
function hasPrograms(node: MapNode): boolean {
  return node.children?.some((child) => child.id.startsWith(PROGRAM)) ?? false;
}

/** Each outcome's calls under `node`, in the tools table's order. */
export function outcomeCounts(node: MapNode): Map<OutcomeKey, number> {
  const counts = new Map<OutcomeKey, number>();
  const visit = (current: MapNode) => {
    const key = outcomeKeyOf(current.id);
    if (key !== null) counts.set(key, (counts.get(key) ?? 0) + current.value);
    for (const child of current.children ?? []) visit(child);
  };
  visit(node);
  return counts;
}

/** The legend's first heading at `depth` zoomed in on `focus`, naming what its rows are. */
function legendHeading(depth: number, focus: MapNode): string {
  if (depth === 0) return "Kind and tool";
  if (depth === 1) return focus.children?.some(hasPrograms) === true ? "Tool and program" : "Tool";
  return hasPrograms(focus) ? "Program" : "Outcome";
}

/** The hover card's rows for an arc, none for an outcome. */
function callDetails(
  node: MapNode,
  path: readonly string[],
  toolOfProgram: ReadonlyMap<string, MapNode>,
) {
  if (outcomeKeyOf(node.id) !== null) return null;
  const counts = outcomeCounts(node);
  const tool = toolOfProgram.get(node.id);
  // Failed calls of the calls with a known outcome, as the tools table reads it.
  const knownCount = totalOf(node) - (counts.get("unknown") ?? 0);
  return (
    <CardDivider>
      {tool !== undefined && (
        <>
          {/* Zoomed into the tool, the card's share above already is this one. */}
          {path.at(-1) !== tool.id && (
            <CardRow name={`Share of ${tool.label}`}>
              {formatShare(totalOf(node) / totalOf(tool))}
            </CardRow>
          )}
          <CardRow name="Failure rate">
            {knownCount > 0 ? formatShare((counts.get("failed") ?? 0) / knownCount) : NO_VALUE}
          </CardRow>
        </>
      )}
      {OUTCOME_KEYS.filter((key) => (counts.get(key) ?? 0) > 0).map((key) => (
        <CardRow key={key} name={OUTCOME_NAMES[key]} swatch={<Swatch color={OUTCOME_FILLS[key]} />}>
          {formatCount(counts.get(key) ?? 0)}
        </CardRow>
      ))}
    </CardDivider>
  );
}

interface CallMapProps {
  timeWindow: TimeWindow;
  nowMs: number;
  /** The page's harness filter, which the map follows. */
  harness: Harness | undefined;
}

/**
 * Every tool call in the range as a zoomable sunburst (web/DESIGN.md "Charts"): kinds of
 * tool on the inner ring in the categorical scale, their tools on the outer in each kind's colour a
 * step further from the card, a shell tool's lead programs under it a step further again, and zoomed
 * in, how each call ended in its state colour (failed red, refused amber, cancelled grey, succeeded
 * neutral), keyed under the map with each outcome's share of the calls in view. Crumbs in the title row zoom back out, as do the centre, Escape and
 * the shared Reset view.
 */
export function CallMap({ timeWindow, nowMs, harness }: CallMapProps) {
  const [ref, hasShown] = useHasShown();
  const calls = useQuery({ ...callMapOptions(timeWindow, nowMs, harness), enabled: hasShown });
  const [zoom, setZoom] = useState<readonly string[]>([]);
  const [isAllShown, setIsAllShown] = useState(false);
  // The dialog opens on its title: a focused row would light its arc and dim the rest.
  const dialogTitleRef = useRef<HTMLHeadingElement>(null);
  const response = calls.data?.data;
  const root = response === undefined ? null : callTree(response);
  // A filter or range that drops the zoomed kind or tool zooms back to where the data still is.
  const path = root === null ? [] : nodesOnPath(root, zoom).map((node) => node.id);
  // "Every call", then each step zoomed into.
  const crumbs = root === null ? [] : [root, ...nodesOnPath(root, path)];
  // Each lead program's shell tool, for its share of the tool's calls.
  const toolOfProgram = new Map(
    (root?.children ?? []).flatMap((kind) =>
      (kind.children ?? []).flatMap((tool) =>
        (tool.children ?? [])
          .filter((part) => part.id.startsWith(PROGRAM))
          .map((program) => [program.id, tool] as const),
      ),
    ),
  );
  // Kinds take the categorical scale by size, so the busiest kind is always the first colour.
  const kindFill = new Map(
    (root?.children ?? [])
      .toSorted((a, b) => totalOf(b) - totalOf(a))
      .map((kind, index) => [kind.id, KIND_FILLS[index] ?? OTHER_FILL]),
  );
  // Each tool's and program's kind, whose colour it wears.
  const kindOfArc = new Map(
    (root?.children ?? []).flatMap((kind) =>
      (kind.children ?? []).flatMap((tool) => [
        [tool.id, kind.id] as const,
        ...(tool.children ?? [])
          .filter((part) => part.id.startsWith(PROGRAM))
          .map((program) => [program.id, kind.id] as const),
      ]),
    ),
  );
  const fill = (node: MapNode): string => {
    const outcome = outcomeKeyOf(node.id);
    if (outcome !== null) return OUTCOME_FILLS[outcome];
    const isProgram = node.id.startsWith(PROGRAM);
    const base = kindFill.get(kindOfArc.get(node.id) ?? node.id) ?? OTHER_FILL;
    // A tool wears its kind's colour a step toward the text colour (lighter in dark, darker in
    // light), and a program its tool's a step further, so the rings read apart and every arc keeps
    // 3:1 on the card: kinds from 4.48:1 (light) and 3.91:1 (dark), tools 6.03 and 5.13:1, programs
    // 8.12 and 6.94:1; each step stays 15 or more ΔE2000 from the state colours and the accent.
    if (isProgram) return `color-mix(in srgb, ${base} 60%, var(--foreground))`;
    return kindOfArc.has(node.id) ? `color-mix(in srgb, ${base} 80%, var(--foreground))` : base;
  };
  // How the focus's calls ended, for the key, which shows it at rest as well as zoomed in.
  const focus = root === null ? null : nodeAt(root, path);
  const focusOutcomes = focus === null ? new Map<OutcomeKey, number>() : outcomeCounts(focus);
  const focusTotal = focus === null ? 0 : totalOf(focus);
  // What the panel's map and the dialog's share: one zoom, one key, one set of colours.
  const sunburst =
    root === null
      ? null
      : {
          root,
          path,
          onZoom: setZoom,
          format: formatCount,
          measure: "calls",
          legendHeading: legendHeading(path.length, nodeAt(root, path)),
          figureKey: (
            // Wraps on a narrow map rather than run past it.
            <p className="flex min-h-5 flex-wrap items-center justify-center gap-x-3 gap-y-1 text-xs text-muted-foreground">
              {OUTCOME_KEYS.filter((key) => (focusOutcomes.get(key) ?? 0) > 0).map((key) => (
                <span key={key} className="flex items-center gap-1.5 whitespace-nowrap">
                  <Swatch color={OUTCOME_FILLS[key]} />
                  {OUTCOME_NAMES[key]}
                  <span className="text-foreground tabular-nums">
                    {formatShare((focusOutcomes.get(key) ?? 0) / focusTotal)}
                  </span>
                </span>
              ))}
            </p>
          ),
          fill,
          details: (node: MapNode) => callDetails(node, path, toolOfProgram),
        };
  return (
    <Panel
      ref={ref}
      title="Call map"
      info={
        <InfoTip label="About the call map">
          Every tool call in the range: kinds of tool on the inner ring, their tools on the outer.
          Click an arc to zoom into it: a shell tool breaks down by each call&apos;s lead program,
          and every tool and program by how its calls ended. The centre, Escape or the crumbs zoom
          back out.
        </InfoTip>
      }
      {...(root === null
        ? {}
        : {
            context: (
              <span className="flex min-w-0 items-center gap-1">
                {crumbs.map((node, index) => (
                  <Fragment key={node.id}>
                    {index > 0 && (
                      <ChevronRightIcon aria-hidden="true" className="size-3.5 shrink-0" />
                    )}
                    <button
                      type="button"
                      aria-current={index === crumbs.length - 1 || undefined}
                      onClick={() => setZoom(path.slice(0, index))}
                      className="max-w-48 min-w-0 truncate rounded-sm px-1 hover:text-foreground focus-visible:outline-2 focus-visible:outline-ring aria-current:text-foreground"
                    >
                      {node.label}
                    </button>
                  </Fragment>
                ))}
                <span className="ml-2 shrink-0 tabular-nums">
                  {formatCount(totalOf(nodeAt(root, path)))} calls
                </span>
              </span>
            ),
          })}
      state={queryPanelState(
        calls,
        root !== null && totalOf(root) === 0 ? "No tool calls in this range" : null,
      )}
      emptySize="compact"
      skeleton={
        <div aria-hidden="true" className="grid md:grid-cols-2">
          {/* The map and its key's line, centred in the left half. */}
          <div className="flex flex-col items-center justify-center gap-3 px-5 py-(--section-head-gap)">
            <Skeleton shape="disc" className="size-75" />
            <div className="h-5" />
          </div>
          {/* The legend table's header and the dozen rows the typical range lists. */}
          <div>
            <div className="h-8" />
            <SkeletonRows rows={LEGEND_ROWS} />
          </div>
        </div>
      }
      body="flush"
    >
      {sunburst !== null && (
        <>
          <ResetView isChanged={path.length > 0} onReset={() => setZoom([])} />
          <ZoomSunburst
            {...sunburst}
            size={300}
            rowLimit={{ rows: LEGEND_ROWS, onShowAll: () => setIsAllShown(true) }}
          />
          {/* Every row, beside the map at a reading size, so the panel itself never grows. */}
          <Dialog
            open={isAllShown}
            onOpenChange={(open, details) => {
              // Zoomed in, Escape steps the map out, as on the page, and leaves the dialog open;
              // the map steps out itself when the key reached it first.
              if (!open && details.reason === "escape-key" && path.length > 0) {
                details.cancel();
                if (!details.event.defaultPrevented) setZoom(path.slice(0, -1));
              } else {
                setIsAllShown(open);
              }
            }}
          >
            <DialogContent layout="panel" initialFocus={dialogTitleRef}>
              <header className="section-head">
                <DialogTitle ref={dialogTitleRef} tabIndex={-1}>
                  Call map
                </DialogTitle>
              </header>
              <ZoomSunburst
                {...sunburst}
                size={360}
                // oxlint-disable-next-line shadcn/no-arbitrary-values -- the legend scrolls within the dialog, the map staying in view
                legendClassName="max-h-[70dvh] overflow-y-auto"
              />
            </DialogContent>
          </Dialog>
        </>
      )}
    </Panel>
  );
}
