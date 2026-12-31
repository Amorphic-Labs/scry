import { displayTag } from "#/lib/display-tag";
import { SessionName } from "#/components/session-name";
import { parallelSessionNames, sessionName } from "#/lib/session-name";
import type {
  GetSessionQueryError,
  GetSessionQueryResult,
} from "@scry/api/endpoints/sessions/sessions";
import type { TreeNodeOutput } from "@scry/api/model";
import type { UseQueryResult } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { NO_VALUE, countOf, formatValue, formatClockSeconds } from "#/components/charts/format";
import BotIcon from "lucide-react/icons/bot";
import SquareTerminalIcon from "lucide-react/icons/square-terminal";
import { Badge } from "#/components/ui/badge";
import { TreeRow } from "#/components/ui/tree-row";
import { InfoTip } from "#/components/ui/info-tip";
import { HeadedSkeleton } from "#/components/headed-skeleton";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { ColumnCell, NARROW_HIDDEN, PHONE_HIDDEN } from "#/components/ui/sortable-table";
import type { Column } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableHead,
  TableHeader,
  TableRow,
  magnitudeColor,
} from "#/components/ui/table";
import { basisAmount, dollarAmounts, useSpendBasis } from "#/lib/billing";
import {
  hasOnlyRunTree,
  sessionState,
  tokenTotal,
} from "#/routes/sessions/-components/session-list";
import type { SessionState } from "#/routes/sessions/-components/session-list";
import { SessionStatus } from "#/routes/sessions/-components/session-status";
import { treeDurationText } from "#/routes/sessions/-components/session-time";
import { SpendAmount } from "#/components/spend-amount";
import { failedPanel } from "#/lib/refresh-failure";
import { SessionSpanBar } from "#/components/trace/session-span-bar";
import { QuarterGrid } from "#/routes/sessions/-components/quarter-grid";
import { TruncatedText } from "#/components/ui/truncated-text";
import { rootTree } from "./session-queries";

type DetailQuery = UseQueryResult<GetSessionQueryResult, GetSessionQueryError>;

type TreeColumnKey =
  | "session"
  | "span"
  | "status"
  | "duration"
  | "calls"
  | "tools"
  | "tokens"
  | "cost"
  | "errors";

const COLUMNS = [
  // Every column is as wide as its content (the shared table's rule), a title cut at 24rem, and the
  // span bar, the fill column, takes the rest, so no title sits far from its figures.
  { key: "session", label: "Session", isNumeric: false, className: "" },
  { key: "span", label: "Span", isNumeric: false, className: NARROW_HIDDEN },
  { key: "status", label: "Status", isNumeric: false, className: PHONE_HIDDEN },
  { key: "duration", label: "Duration", isNumeric: true, className: PHONE_HIDDEN },
  { key: "calls", label: "Model calls", isNumeric: true, className: NARROW_HIDDEN },
  { key: "tools", label: "Tool calls", isNumeric: true, className: NARROW_HIDDEN },
  { key: "tokens", label: "Tokens", isNumeric: true, className: NARROW_HIDDEN },
  { key: "cost", label: "Cost", isNumeric: true, className: "" },
  { key: "errors", label: "Request errors", isNumeric: true, className: PHONE_HIDDEN },
] as const satisfies ReadonlyArray<Column<TreeColumnKey>>;

interface SessionTreeProps {
  sessionId: string;
  /** The session's header, which holds the tree it belongs to. */
  detail: DetailQuery;
}

/**
 * The session's tree, from its root: every session in it with its subtree rolled up, each nested
 * under the session it hangs from, each opening this same page, and this session marked.
 */
export function SessionTree({ sessionId, detail }: SessionTreeProps) {
  const nodes = detail.data === undefined ? undefined : rootTree(detail.data.data).nodes;
  const parallel = parallelSessionNames(nodes ?? []);
  const rows = treeRows(nodes ?? [], detail.dataUpdatedAt);
  const startMs = Math.min(...rows.map(({ span }) => span.fromMs));
  const endMs = Math.max(startMs + 1, ...rows.map(({ span }) => span.toMs));
  const basis = useSpendBasis();
  const costOf = (node: NonNullable<typeof nodes>[number]) =>
    basisAmount(dollarAmounts(node.tree.cost_estimated_nano_usd), basis);
  const costMax = Math.max(0, ...(nodes ?? []).map(costOf));
  return (
    <Panel
      title="Session tree"
      {...(nodes === undefined
        ? {}
        : {
            sub: countOf(nodes.length, "session"),
          })}
      info={
        <InfoTip label="About the session tree">
          Each row&apos;s figures roll up the sessions below it.
        </InfoTip>
      }
      body="flush"
      state={treeState(detail)}
      skeleton={<HeadedSkeleton rows={2} />}
    >
      {nodes !== undefined && (
        <Table scroll="page">
          <TableHeader>
            <TableRow>
              {COLUMNS.map((column) => (
                <TableHead
                  key={column.key}
                  variant={column.isNumeric ? "numeric" : "default"}
                  className={column.className}
                  isFill={column.key === "span"}
                >
                  {column.key === "span" && Number.isFinite(startMs) ? (
                    <span className="flex justify-between">
                      <span>{formatClockSeconds(startMs)}</span>
                      <span>{formatClockSeconds(endMs)}</span>
                    </span>
                  ) : (
                    column.label
                  )}
                </TableHead>
              ))}
            </TableRow>
          </TableHeader>
          <TableBody>
            {rows.map(({ node, depth, span }) => (
              <NodeRow
                key={node.session.id}
                node={node}
                name={parallel.get(node.session.id) ?? sessionName(node.session)}
                depth={depth}
                isCurrent={node.session.id === sessionId}
                span={span}
                treeStartMs={startMs}
                treeEndMs={endMs}
                costTint={magnitudeColor(costOf(node), costMax)}
              />
            ))}
          </TableBody>
        </Table>
      )}
    </Panel>
  );
}

function treeState(detail: DetailQuery): PanelState {
  switch (detail.status) {
    case "pending":
      return { status: "pending" };
    case "error":
      return failedPanel(detail);
    case "success":
      return { status: "success" };
    default: {
      const unknown: never = detail;
      throw new Error(`cannot show tree query ${JSON.stringify(unknown)}`);
    }
  }
}

interface TreeRowData {
  readonly node: TreeNodeOutput;
  readonly depth: number;
  readonly span: NodeSpan;
}

/** Each node with its depth and span. The API lists each parent before its children. */
function treeRows(nodes: readonly TreeNodeOutput[], nowMs: number): TreeRowData[] {
  const depths = new Map<string, number>();
  return nodes.map((node) => {
    const parentDepth =
      node.tree_parent_session_id === null ? undefined : depths.get(node.tree_parent_session_id);
    // A node whose parent is the absent root sits one level in, as its siblings do.
    const depth = node.tree_parent_session_id === null ? 0 : (parentDepth ?? 0) + 1;
    depths.set(node.session.id, depth);
    return { node, depth, span: nodeSpan(node, nowMs) };
  });
}

interface NodeSpan {
  readonly fromMs: number;
  readonly toMs: number;
  readonly state: SessionState;
}

/** A node's own span and status at the time the tree was read. */
function nodeSpan(node: TreeNodeOutput, nowMs: number): NodeSpan {
  const { session } = node;
  const state = sessionState(session, nowMs);
  const fromMs = Date.parse(session.start);
  const last = session.end ?? session.last_activity_at;
  let toMs = fromMs;
  if (state.level === "running") toMs = nowMs;
  else if (last !== null) toMs = Date.parse(last);
  return { fromMs, toMs: Math.max(fromMs, toMs), state };
}

interface NodeRowProps extends TreeRowData {
  readonly name: string;
  readonly isCurrent: boolean;
  readonly treeStartMs: number;
  readonly treeEndMs: number;
  readonly costTint: string | undefined;
}

function NodeRow({
  node,
  name,
  depth,
  isCurrent,
  span,
  treeStartMs,
  treeEndMs,
  costTint,
}: NodeRowProps) {
  const { session, tree } = node;
  const isRunOnly = hasOnlyRunTree(session, tree);
  const isRunning = span.state.level === "running";
  return (
    <TableRow
      isSelected={isCurrent}
      className="relative"
      // A failed session is an attention row (web/DESIGN.md "Colour").
      {...(session.status === "error" ? { level: "critical" as const } : {})}
    >
      <ColumnCell columns={COLUMNS} column="session">
        {/* The shared tree row: each level one 20px slot in, its guide through the parent's
            chevron. A click anywhere in the row still opens its link (`TableRow`). */}
        <TreeRow
          depth={depth}
          icon={
            depth === 0 ? (
              <SquareTerminalIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
            ) : (
              <BotIcon aria-hidden="true" className="size-3.5 text-muted-foreground" />
            )
          }
        >
          <span className="flex max-w-96 min-w-0 items-center gap-3 *:focus-visible:outline-2 *:focus-visible:outline-ring">
            <TruncatedText
              render={<Link to="/sessions/$sessionId" params={{ sessionId: session.id }} />}
            >
              <SessionName isPrompt={session.first_prompt !== null}>{name}</SessionName>
            </TruncatedText>
            {session.relation !== null && (
              <Badge className="shrink-0">{displayTag(session.relation)}</Badge>
            )}
          </span>
        </TreeRow>
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="span" variant="chart">
        <span className="relative block">
          <QuarterGrid />
          <SessionSpanBar
            startMs={treeStartMs}
            endMs={treeEndMs}
            fromMs={span.fromMs}
            toMs={span.toMs}
            isRunning={isRunning}
            isFailed={session.status === "error"}
            // The cursor line runs the row's full 32px, as the quarter gridlines do, so stacked
            // rows draw it unbroken.
            className="[&>[data-cursor-line]]:-inset-y-2"
          />
        </span>
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="status">
        <SessionStatus state={span.state} />
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="duration" variant="numeric">
        {treeDurationText(tree.duration_ms, { end: session.end, isRunning })}
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="calls" variant="numeric">
        {isRunOnly ? NO_VALUE : formatValue(tree.llm_call_count, "count")}
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="tools" variant="numeric">
        {isRunOnly ? NO_VALUE : formatValue(tree.tool_call_count, "count")}
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="tokens" variant="numeric">
        {isRunOnly ? NO_VALUE : formatValue(tokenTotal(tree.tokens), "count")}
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="cost" variant="numeric" tint={costTint}>
        {isRunOnly ? (
          NO_VALUE
        ) : (
          <SpendAmount
            cost={tree.cost_estimated_nano_usd}
            unpricedLineCount={tree.unpriced_line_count}
          />
        )}
      </ColumnCell>
      <ColumnCell columns={COLUMNS} column="errors" variant="numeric">
        <span className={tree.error_count > 0 ? "text-critical" : "text-fg-3"}>
          {isRunOnly ? NO_VALUE : formatValue(tree.error_count, "count")}
        </span>
      </ColumnCell>
    </TableRow>
  );
}
