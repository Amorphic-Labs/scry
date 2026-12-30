import { useQuery } from "@tanstack/react-query";
import { useState } from "react";
import { formatCount } from "#/components/charts/format";
import { FlowSankey } from "#/components/map/flow-sankey";
import type { FlowLink, FlowNode } from "#/components/map/flow-sankey";
import { harnessColor } from "#/components/report/report-kit";
import { Panel } from "#/components/ui/panel";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { HARNESSES, harnessLabel, isHarness } from "#/lib/harness";
import { useHasShown } from "#/lib/has-shown";
import { dimensionOf, metricPagesQueryOptions } from "#/lib/metric-pages";
import { queryPanelState } from "#/lib/query-panel-state";
import { windowQueryOptions } from "#/lib/time-range";
import type { TimeWindow } from "#/lib/time-range";
import { DiagramSkeleton } from "./diagram-skeleton";

const KIND_NODES: readonly FlowNode[] = [
  { id: "k:cache_read", label: "Cache read", color: "var(--tok-read)" },
  { id: "k:cache_write", label: "Cache write", color: "var(--tok-write)" },
  { id: "k:input_uncached", label: "Uncached input", color: "var(--tok-uncached)" },
  { id: "k:output", label: "Output", color: "var(--tok-output)" },
];

const BILLING_NODES: readonly FlowNode[] = [
  { id: "b:included", label: "Plan", color: "var(--bill-included)" },
  { id: "b:metered", label: "API", color: "var(--bill-metered)" },
  { id: "b:overflow", label: "Extra usage", color: "var(--bill-overflow)" },
  { id: "b:unknown", label: "Billing unknown", color: "var(--bill-unknown)", isRemainder: true },
];

const HARNESS_NODES: readonly FlowNode[] = [...HARNESSES, null].map((harness) => ({
  id: `h:${harness ?? "unknown"}`,
  label: harnessLabel(harness),
  color: harnessColor(harness),
}));

/** All cache writes share a flow, including those without a reported lifetime. */
function kindId(kind: string | null): string {
  return kind === "cache_write_5m" ||
    kind === "cache_write_1h" ||
    kind === "cache_write_unspecified"
    ? "k:cache_write"
    : `k:${kind ?? "output"}`;
}

interface TokenFlowProps {
  timeWindow: TimeWindow;
  nowMs: number;
}

/**
 * Where the tokens went as a compact Sankey diagram: from each harness through cache reads, cache
 * writes, uncached input and output to the billing kind they ran under. Tokens add across billing
 * kinds; money never does, so the flow carries no dollars.
 */
export function TokenFlow({ timeWindow, nowMs }: TokenFlowProps) {
  const [scope, setScope] = useState<"all" | "new">("all");
  const [focusId, setFocusId] = useState<string | null>(null);
  const [ref, hasShown] = useHasShown();
  const flow = useQuery({
    ...windowQueryOptions({ range: timeWindow.range, compare: "off" }, nowMs, (span) =>
      metricPagesQueryOptions("scry.tokens", {
        ...span,
        group_by: ["harness", "kind", "billing_kind"],
      }),
    ),
    enabled: hasShown,
  });
  const keep = (kind: string) => scope === "all" || kind !== "k:cache_read";
  const sums = new Map<string, number>();
  const response = flow.data?.data;
  for (const series of response?.series ?? []) {
    if (response === undefined) break;
    const tokens = series.points.reduce((sum, point) => sum + (point.values[0] ?? 0), 0);
    const id = dimensionOf(response, series, "harness");
    const harness = `h:${id !== null && isHarness(id) ? id : "unknown"}`;
    const kind = kindId(dimensionOf(response, series, "kind"));
    const billing = `b:${dimensionOf(response, series, "billing_kind") ?? "unknown"}`;
    if (!keep(kind)) continue;
    sums.set(`${harness}|${kind}`, (sums.get(`${harness}|${kind}`) ?? 0) + tokens);
    sums.set(`${kind}|${billing}`, (sums.get(`${kind}|${billing}`) ?? 0) + tokens);
  }
  // Every link wears its token kind's colour, so the kinds read through to billing.
  const links: FlowLink[] = [...sums].map(([key, value]) => {
    const [source = "", target = ""] = key.split("|");
    const kind = source.startsWith("k:") ? source : target;
    return {
      source,
      target,
      value,
      color: KIND_NODES.find((node) => node.id === kind)?.color ?? "var(--fg-3)",
    };
  });
  const total = links
    .filter((link) => link.source.startsWith("h:"))
    .reduce((sum, link) => sum + link.value, 0);
  return (
    <Panel
      ref={ref}
      title="Token flow"
      {...(response === undefined ? {} : { sub: `${formatCount(total)} tokens` })}
      subWidth="wide"
      state={queryPanelState(
        flow,
        response !== undefined && links.length === 0 ? "No tokens in this range" : null,
      )}
      emptySize="compact"
      skeleton={<DiagramSkeleton diagram="flow" />}
      body="padded"
      actions={
        <ToggleGroup
          variant="segmented"
          size="sm"
          aria-label="Tokens shown"
          value={[scope]}
          onValueChange={([pressed]) => {
            if (pressed === "all" || pressed === "new") setScope(pressed);
          }}
        >
          <ToggleGroupItem value="all">All tokens</ToggleGroupItem>
          <ToggleGroupItem value="new">New tokens</ToggleGroupItem>
        </ToggleGroup>
      }
    >
      <FlowSankey
        nodes={[...HARNESS_NODES, ...KIND_NODES, ...BILLING_NODES]}
        links={links}
        format={formatCount}
        measure="tokens"
        columns={["Harness", "Token kind", "Billing"]}
        height={300}
        focusId={focusId}
        onFocus={setFocusId}
      />
    </Panel>
  );
}
