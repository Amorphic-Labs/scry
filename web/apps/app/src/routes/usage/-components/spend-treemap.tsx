import { getCostliestSessionsQueryOptions } from "@scry/api/endpoints/usage-cost/usage-cost";
import type { CostliestSessionsOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { cn } from "cn";
import { Fragment, useState } from "react";
import { countOf } from "#/components/charts/format";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { formatMapMoney } from "#/components/map/tile-label";
import { ZoomTreemap, nodeAt, nodesOnPath, totalOf } from "#/components/map/zoom-treemap";
import type { MapNode } from "#/components/map/zoom-treemap";
import { Panel } from "#/components/ui/panel";
import {
  MONEY_SYMBOLS,
  SPEND_BASIS_EMPTY_PHRASES,
  SPEND_BASIS_PHRASES,
  basisAmount,
  dollarAmounts,
  useSpendBasis,
} from "#/lib/billing";
import type { BillingAmounts, SpendBasis } from "#/lib/billing";
import { folderName } from "#/lib/folder-name";
import { useHasShown } from "#/lib/has-shown";
import { harnessName } from "#/lib/harness";
import { queryPanelState } from "#/lib/query-panel-state";
import { givenName } from "#/lib/session-name";
import { SLOW_READ } from "#/lib/slow-read";
import { windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { DiagramSkeleton } from "./diagram-skeleton";

type MapTree = CostliestSessionsOutput["items"][number];

// The trees the treemap lays out; the rest of the range's money is one hatched remainder.
const MAP_TREE_COUNT = 100;
const REPO = "repo:";
const SESSION = "s:";
const REST = "rest";

/** The treemap's tree: each repository folder with its session trees, and the remainder. */
function buildRoot(
  rows: readonly MapTree[],
  basis: SpendBasis,
  rangeTotal: number | null,
): MapNode {
  const byCwd = new Map<string, MapTree[]>();
  for (const row of rows) byCwd.set(row.cwd ?? "", [...(byCwd.get(row.cwd ?? "") ?? []), row]);
  const repos: MapNode[] = [...byCwd].map(([cwd, trees]) => ({
    id: `${REPO}${cwd}`,
    label: cwd === "" ? "No folder" : folderName(cwd),
    value: 0,
    note: countOf(trees.length, "session"),
    children: trees.map((row) => ({
      id: `${SESSION}${row.session_id}`,
      label: givenName(row) ?? row.session_id.slice(0, 12),
      note: harnessName(row.harness),
      value: basisAmount(dollarAmounts(row.cost_estimated_nano_usd), basis),
    })),
  }));
  const listed = repos.reduce((sum, repo) => sum + totalOf(repo), 0);
  const rest = rangeTotal === null ? 0 : rangeTotal - listed;
  // A remainder under a cent is rounding between the two reads, not spend.
  const remainder: MapNode[] =
    rest > 0.01 && rows.length >= MAP_TREE_COUNT
      ? [
          {
            id: REST,
            label: `Outside the top ${MAP_TREE_COUNT}`,
            value: rest,
            isRemainder: true,
            note: "smaller trees",
          },
        ]
      : [];
  return { id: "all", label: "All repositories", value: 0, children: [...repos, ...remainder] };
}

interface SpendTreemapProps {
  timeWindow: TimeWindow;
  nowMs: number;
  /** The range's money per billing kind, for the remainder outside the listed trees. */
  rangeAmounts: BillingAmounts | null;
}

/** The shared empty state's message: no session in the range, or none that spent on this basis. */
function emptyMessageOf(
  rowCount: number | null,
  total: number | null,
  basis: SpendBasis,
): string | null {
  if (rowCount === 0) return "No session spent anything in this range";
  return total === 0 ? `${SPEND_BASIS_EMPTY_PHRASES[basis]} in this range` : null;
}

/**
 * The range's money toward the top bar's basis by repository, then session tree. Clicking a
 * repository zooms into its sessions; clicking a session opens it. Its caller keys it by the basis,
 * so a new basis opens on every repository.
 */
export function SpendTreemap({ timeWindow, nowMs, rangeAmounts }: SpendTreemapProps) {
  const basis = useSpendBasis();
  const [path, setPath] = useState<readonly string[]>([]);
  const [ref, hasShown] = useHasShown();
  const trees = useQuery({
    ...windowQueryOptions({ range: timeWindow.range, compare: "off" }, nowMs, (span) => ({
      ...getCostliestSessionsQueryOptions({
        ...span,
        limit: MAP_TREE_COUNT,
        rank_by: basis,
        tree: true,
      }),
      meta: SLOW_READ,
    })),
    enabled: hasShown,
  });
  const rows = trees.data?.data.items ?? null;
  const root =
    rows === null
      ? null
      : buildRoot(rows, basis, rangeAmounts === null ? null : basisAmount(rangeAmounts, basis));
  const focus = root === null ? null : nodeAt(root, path);
  const crumbs = root === null ? [] : nodesOnPath(root, path);
  // An empty map is the shared empty state, not a treemap drawing nothing.
  const emptyMessage = emptyMessageOf(
    rows?.length ?? null,
    root === null ? null : totalOf(root),
    basis,
  );
  return (
    <Panel
      ref={ref}
      title="Spend map"
      state={queryPanelState(trees, emptyMessage)}
      emptySize="compact"
      skeleton={<DiagramSkeleton diagram="map" />}
      body="padded"
    >
      {root !== null && (
        <ZoomTreemap
          root={root}
          path={path}
          onZoom={setPath}
          selectedId={null}
          onSelect={(_, nextPath) => setPath(nextPath)}
          format={(dollars) => `${MONEY_SYMBOLS[basis]}${formatMapMoney(dollars)}`}
          measure={SPEND_BASIS_PHRASES[basis]}
          // As tall as Token flow's diagram beside it less the zoom row, so the pair ends level.
          height={264}
          empty={`${SPEND_BASIS_EMPTY_PHRASES[basis]} in this range`}
          nav={
            <nav aria-label="Spend map zoom" className="-ml-1 flex min-w-0 items-center gap-1">
              <button
                type="button"
                onClick={() => setPath([])}
                className={cn(
                  "shrink-0 rounded-sm px-1 text-muted-foreground hover:text-foreground",
                  path.length === 0 && "text-foreground",
                )}
              >
                All repositories
              </button>
              {crumbs.map((node, index) => (
                <Fragment key={node.id}>
                  <ChevronRightIcon aria-hidden="true" className="size-3.5 shrink-0 text-fg-3" />
                  <button
                    type="button"
                    onClick={() => setPath(path.slice(0, index + 1))}
                    className="max-w-56 truncate rounded-sm px-1 text-foreground"
                  >
                    {node.label}
                  </button>
                </Fragment>
              ))}
              {focus?.id.startsWith(SESSION) === true && (
                <Link
                  to="/sessions/$sessionId"
                  params={{ sessionId: focus.id.slice(SESSION.length) }}
                  className="ml-2 shrink-0 text-foreground underline decoration-fg-3 underline-offset-4 hover:decoration-current"
                >
                  Open the session
                </Link>
              )}
            </nav>
          }
        />
      )}
    </Panel>
  );
}
