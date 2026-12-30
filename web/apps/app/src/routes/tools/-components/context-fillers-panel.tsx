import type { ReactNode, RefCallback } from "react";
import { NO_VALUE, formatCount, formatShare } from "#/components/charts/format";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import type { PanelState } from "#/components/ui/panel";
import { ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { CONTEXT_COST_NOTE, SHARED_CONTEXT_COST_NOTE, ContextCostText } from "./context-cost-text";
import { TruncatedText } from "#/components/ui/truncated-text";
import { CardRow } from "#/components/ui/hover-card";
import { SplitBar } from "./split-bar";
import { KINDS } from "./tool-kinds";
import { ToolNameLink, rowTabStop } from "./tool-name-link";
import type { ToolRow } from "./tool-rows";

/** A row with context tokens of its own, which the panel ranks. */
interface FillerRow extends ToolRow {
  readonly contextTokens: number;
}

/** `rows` with context tokens, the most first, ties by id so they don't jump between refetches. */
function rankedFillers(rows: readonly ToolRow[]): FillerRow[] {
  const fillers = rows.filter((row): row is FillerRow => row.contextTokens !== null);
  fillers.sort((a, b) => b.contextTokens - a.contextTokens || a.id.localeCompare(b.id));
  return fillers;
}

/** A row's context tokens with a bar of their share of `scaleTokens`, the top row's. */
function TokensCell({ tokens, scaleTokens }: { tokens: number; scaleTokens: number }) {
  return (
    <span className="flex items-center justify-end gap-2">
      <TruncatedText
        className="relative z-1 flex-1 overflow-visible @max-md/table:hidden"
        tip={
          <>
            <CardRow name="Context tokens">{formatCount(tokens)}</CardRow>
            <CardRow name="Of the top row's">
              {scaleTokens > 0 ? formatShare(tokens / scaleTokens) : NO_VALUE}
            </CardRow>
          </>
        }
      >
        <SplitBar
          parts={[
            { key: "tokens", size: tokens, fill: "bg-fg-1" },
            { key: "rest", size: Math.max(scaleTokens - tokens, 0), fill: "bg-transparent" },
          ]}
          className="w-full"
        />
      </TruncatedText>
      {/* A fixed box, so every row's bar starts at the same x. */}
      <span className="inline-block w-12">{formatCount(tokens)}</span>
    </span>
  );
}

interface FillersTableProps {
  rows: readonly FillerRow[];
  /** The tokens a share is of: every listed row's for exclusive rows; null for shared ones. */
  totalTokens: number | null;
  /** What the rows are, plural, as in "Show all 40 tools". */
  noun: string;
  labels: { readonly name: string; readonly tokens: string; readonly cost: string };
  costNote: string;
  /** How many rows show folded; the shared table's default when omitted. */
  rowLimit?: number;
}

function FillersTable({ rows, totalTokens, noun, labels, costNote, rowLimit }: FillersTableProps) {
  const { visible, showAllState } = useRowLimit(
    rows,
    rowLimit === undefined ? {} : { limit: rowLimit },
  );
  const columnCount = totalTokens === null ? 4 : 5;
  const scaleTokens = rows[0]?.contextTokens ?? 0;
  return (
    <Table density="responsive">
      <TableHeader>
        <TableRow>
          <TableHead className="w-64 max-sm:w-32 @max-md/table:w-auto">{labels.name}</TableHead>
          <TableHead variant="numeric" className="w-20 @max-md/table:w-14">
            Calls
          </TableHead>
          <TableHead variant="numeric" isFill className="@max-md/table:w-18">
            <span className="@max-sm:block @max-sm:leading-3 @max-sm:whitespace-normal">
              {labels.tokens}
            </span>
          </TableHead>
          {/* Shared rows overlap, so they have no share. */}
          {totalTokens !== null && (
            <TableHead variant="numeric" className="w-18 max-sm:hidden">
              Share
            </TableHead>
          )}
          <TableHead variant="numeric" className="w-28 max-sm:w-24 @max-md/table:w-20">
            <span className="@max-sm:block @max-sm:leading-3 @max-sm:whitespace-normal">
              {labels.cost}
            </span>
          </TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        {visible.map((row) => {
          const { Icon, label } = KINDS[row.kind];
          return (
            <TableRow key={row.id} {...rowTabStop(row)}>
              <TableCell className="max-w-0">
                <span className="flex min-w-0 items-center gap-2">
                  <Icon aria-label={label} className="size-3.5 shrink-0 text-muted-foreground" />
                  <ToolNameLink row={row} />
                </span>
              </TableCell>
              <TableCell variant="numeric">
                {row.calls === null ? NO_VALUE : formatCount(row.calls)}
              </TableCell>
              <TableCell variant="numeric">
                <TokensCell tokens={row.contextTokens} scaleTokens={scaleTokens} />
              </TableCell>
              {totalTokens !== null && (
                <TableCell variant="numeric" className="max-sm:hidden">
                  {totalTokens > 0 ? formatShare(row.contextTokens / totalTokens) : NO_VALUE}
                </TableCell>
              )}
              <TableCell variant="numeric">
                {row.contextCost === null ? (
                  NO_VALUE
                ) : (
                  <ContextCostText cost={row.contextCost} attributed={null} note={costNote} />
                )}
              </TableCell>
            </TableRow>
          );
        })}
        {showAllState !== null && (
          <ShowAllRow columnCount={columnCount} noun={noun} {...showAllState} />
        )}
      </TableBody>
    </Table>
  );
}

interface ContextFillersPanelProps {
  /** Either panel can enter the viewport first, including when jumping to the end. */
  ref: RefCallback<HTMLElement> | null;
  programsState: PanelState;
  programErrors: ReactNode;
  /** The table's rows; null until they and their context tokens load. */
  rows: readonly ToolRow[] | null;
  state: PanelState;
  /** The context reads that failed while the rows still show, as a warning icon after the title. */
  errors: ReactNode;
  /** The section the programs pair with, before them; it spans the page when no program has any. */
  besidePrograms: ReactNode;
}

/**
 * Which tools' results fill the model's context: the programs inside shell calls, whose shared
 * figures overlap and are neither ranked into the share nor summed, beside `besidePrograms`; then
 * every tool, MCP server, skill and subagent type by the context tokens its results added, with its
 * share and estimated cost, across the page.
 */
export function ContextFillersPanel({
  ref,
  rows,
  state,
  programsState,
  programErrors,
  errors,
  besidePrograms,
}: ContextFillersPanelProps) {
  const tools = rankedFillers((rows ?? []).filter((row) => row.kind !== "shell"));
  const programs = rankedFillers((rows ?? []).filter((row) => row.kind === "shell"));
  const totalTokens = tools.reduce((sum, row) => sum + row.contextTokens, 0);
  // Until the rows load, the programs hold their place, so the pair doesn't jump to one.
  const hasPrograms =
    programsState.status === "pending" ||
    programsState.status === "error" ||
    rows === null ||
    programs.length > 0;
  const skeleton = (
    <div aria-hidden="true">
      <div className="h-8" />
      {/* Ten rows and the "Show all" row under them. */}
      <SkeletonRows rows={11} />
    </div>
  );
  return (
    // Halves of the page grid, side by side on wide screens (web/DESIGN.md "Page layout"); the
    // section beside the programs takes the whole row when no program has any.
    <>
      <div {...(hasPrograms ? { "data-width": "half" } : {})} className="flex min-w-0 flex-col">
        {besidePrograms}
      </div>
      {hasPrograms && (
        <div data-width="half" className="flex min-w-0 flex-col">
          <Panel
            ref={ref}
            title="Programs inside shell calls"
            info={
              <>
                <InfoTip label="About programs inside shell calls">
                  Each shares its calls&apos; context with the other programs in them, so these
                  overlap and never add.
                </InfoTip>
                {programErrors}
              </>
            }
            state={programsState}
            skeleton={skeleton}
            body="flush"
          >
            <FillersTable
              rows={programs}
              totalTokens={null}
              noun="programs"
              labels={{ name: "Program", tokens: "Shared context", cost: "Shared est. cost" }}
              costNote={SHARED_CONTEXT_COST_NOTE}
              // Beside the call map, one row past the shared ten, so the pair ends level with the
              // map's legend at its usual size (its kinds and their tools, twelve rows).
              rowLimit={11}
            />
          </Panel>
        </div>
      )}
      <Panel
        ref={ref}
        title="Context fillers"
        info={
          <>
            <InfoTip label="About context fillers">
              The tokens each tool&apos;s results added to the model&apos;s context, and what
              carrying them cost.
            </InfoTip>
            {errors}
          </>
        }
        state={
          state.status === "success" && rows !== null && tools.length === 0
            ? { status: "empty", message: "No measured tool results in this range" }
            : state
        }
        emptySize="compact"
        skeleton={skeleton}
        body="flush"
      >
        <FillersTable
          rows={tools}
          totalTokens={totalTokens}
          noun="tools"
          labels={{ name: "Tool", tokens: "Context tokens", cost: "Est. cost" }}
          costNote={CONTEXT_COST_NOTE}
        />
      </Panel>
    </>
  );
}
