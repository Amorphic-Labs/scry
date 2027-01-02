import { useGetNotifications } from "@scry/api/endpoints/notifications/notifications";
import { destinationName } from "#/lib/notification-destination";
import { Link } from "@tanstack/react-router";
import type { MetricUnitOutput, MonitorOutput, MonitorRunOutput } from "@scry/api/model";
import { TruncatedText } from "#/components/ui/truncated-text";
import { cn } from "cn";
import ChartNoAxesCombinedIcon from "lucide-react/icons/chart-no-axes-combined";
import ListFilterIcon from "lucide-react/icons/list-filter";
import type { ReactNode } from "react";
import { formatAxisMoment, formatCount } from "#/components/charts/format";
import { Panel } from "#/components/ui/panel";
import { modelName } from "#/lib/model-name";
import { valueText } from "./monitor-value";
import { CodeBlock } from "#/components/ui/code-block";
import { monitorFilterLabel, SEVERITY_LABELS } from "#/lib/monitor-rows";
import { DAY_MS } from "#/lib/time-range";
import type { TimeSpan } from "#/lib/time-range";
import { NO_DATA_LABELS, SEVERITIES, SEVERITY_ICONS, matchSentence } from "./monitor-condition";
import { secondsText } from "./monitor-draft";
import { MonitorQueryLink } from "./monitor-query-link";

/** Label and value rows, 32px tall, the labels in a 96px column or as wide as each label. */
function Facts({ className, children }: { className?: string; children: ReactNode }) {
  return <dl className={cn("m-0 flex flex-col text-sm", className)}>{children}</dl>;
}

function Fact({
  label,
  isData = false,
  isLabelWide = false,
  children,
}: {
  label: ReactNode;
  isData?: boolean;
  /** Sizes the label to its text, for parameter names longer than the label column. */
  isLabelWide?: boolean;
  children: ReactNode;
}) {
  return (
    // Label and value open on 20px lines from one top, so a value that wraps keeps its label on its
    // first line, and an icon in either never moves the text.
    <div className="flex min-w-0 items-start">
      <dt
        className={cn(
          "flex shrink-0 items-center py-1.5 text-xs/5 text-muted-foreground",
          isLabelWide ? "pr-3" : "w-24",
        )}
      >
        {label}
      </dt>
      <dd
        className={cn(
          "m-0 flex min-w-0 flex-1 flex-wrap items-center gap-x-1.5 py-1.5 leading-5",
          isData && "text-xs/5 break-all tabular-nums",
        )}
      >
        {children}
      </dd>
    </div>
  );
}

/**
 * One part of the overview under a hairline: a 44px head, so a control in it has 8px above and
 * below like a title row's, then its facts.
 */
function FactsSection({
  title,
  actions,
  children,
}: {
  title: string;
  actions?: ReactNode;
  children: ReactNode;
}) {
  return (
    <section className="border-t border-line">
      <header className="flex h-11 items-center gap-2">
        <h3 className="text-xs font-medium text-fg-1">{title}</h3>
        {/* A ghost button's glyphs, not its hover box, end on the content edge. */}
        {actions !== undefined && <div className="-mr-2.5 ml-auto flex">{actions}</div>}
      </header>
      {children}
    </section>
  );
}

/** A span of time in words, minutes and seconds under an hour: "4 min 27 s", "12 s". */
function spanText(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 60) return `${seconds} s`;
  if (seconds < 3600)
    return `${Math.floor(seconds / 60)} min${seconds % 60 === 0 ? "" : ` ${seconds % 60} s`}`;
  const minutes = Math.round(seconds / 60);
  return `${Math.floor(minutes / 60)} h${minutes % 60 === 0 ? "" : ` ${minutes % 60} min`}`;
}

/** How a run went, in a few words: its failure, or how many groups or rows crossed. */
function runOutcome(run: MonitorRunOutput, isMatch: boolean): string {
  switch (run.status.kind) {
    case "query_failed":
      return "query failed";
    case "rows_unfit":
      return "rows unfit";
    case "write_failed":
      return "alert write failed";
    case "ok": {
      const count = run.crossing.length;
      if (count === 0) return "OK";
      return `${formatCount(count)} ${isMatch ? "row" : "group"}${count === 1 ? "" : "s"} crossing`;
    }
    default: {
      const unknown: never = run.status;
      throw new Error(`cannot describe run status ${JSON.stringify(unknown)}`);
    }
  }
}

interface MonitorFactsProps {
  monitor: MonitorOutput;
  /** The monitor's state, as the page shows it. */
  stateLabel: ReactNode;
  unit: MetricUnitOutput | null;
  /** The newest returned run; undefined when none has been returned. */
  lastRun: MonitorRunOutput | undefined;
  nextRunAt: string | null;
  nowMs: number;
  /** The window the page charts, which Open in Query reads. */
  range: TimeSpan;
}

/** A monitor's overview beside its charts: where it stands, its query, condition and schedule. */
export function MonitorFacts({
  monitor,
  stateLabel,
  unit,
  lastRun,
  nextRunAt,
  nowMs,
  range,
}: MonitorFactsProps) {
  const { condition, query } = monitor;
  const isMatch = condition.kind === "match";
  let nextRun = "Not scheduled yet";
  if (!monitor.is_enabled) nextRun = "Off";
  else if (monitor.disabled_until !== null && Date.parse(monitor.disabled_until) > nowMs)
    nextRun = `After ${formatAxisMoment(Date.parse(monitor.disabled_until), 7 * DAY_MS)}`;
  else if (nextRunAt !== null) {
    const inMs = Date.parse(nextRunAt) - nowMs;
    nextRun =
      inMs > 0 ? `in ${spanText(inMs)}` : formatAxisMoment(Date.parse(nextRunAt), 7 * DAY_MS);
  }
  const groupBy = monitor.group_by.join(", ").replaceAll("_", " ");
  const kind = isMatch
    ? `Match${monitor.group_by.length === 0 ? "" : `, keyed by ${monitor.group_by.join(", ")}`}`
    : `Threshold${groupBy === "" ? "" : `, per ${groupBy}`}`;
  const KindIcon = isMatch ? ListFilterIcon : ChartNoAxesCombinedIcon;
  const delay = monitor.delay_seconds === 0 ? "now" : `${secondsText(monitor.delay_seconds)} ago`;
  const trigger =
    monitor.trigger_from_runs > 1
      ? `Fires after ${monitor.trigger_after_runs} of the last ${monitor.trigger_from_runs} runs cross.`
      : "Fires on the first run that crosses.";
  let alerts = "";
  if (!isMatch)
    alerts = monitor.is_per_group ? " One alert per group." : " One alert for all groups.";
  return (
    <Panel title="Overview" body="padded" state={{ status: "success" }}>
      {monitor.description !== "" && (
        <p className="pb-4 text-sm text-fg-1">{monitor.description}</p>
      )}
      <Facts>
        <Fact label="State">{stateLabel}</Fact>
        <Fact label="Sends to">
          {monitor.category === "resource" ? (
            "Shown on System health only"
          ) : (
            <Recipients monitor={monitor} />
          )}
        </Fact>
        <Fact label="Last run">
          {lastRun === undefined
            ? "None returned"
            : `${spanText(nowMs - Date.parse(lastRun.ran_at))} ago, ${runOutcome(lastRun, isMatch)}`}
        </Fact>
        <Fact label="Next run">{nextRun}</Fact>
        <Fact label="Kind">
          <KindIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
          <span className="min-w-0 flex-1">{kind}</span>
        </Fact>
        <Fact label="Category">{monitorFilterLabel(monitor.category)}</Fact>
        <Fact label="Made by">{monitor.origin.kind === "builtin" ? "Built in" : "You"}</Fact>
        {monitor.setting_key !== null && (
          <Fact label="Fix" isData>
            {monitor.setting_key}
          </Fact>
        )}
      </Facts>
      <FactsSection
        title="Query"
        actions={
          <MonitorQueryLink
            // A source or span change detaches pending compile callbacks; clock updates keep the click's window.
            key={JSON.stringify([monitor.id, query, monitor.group_by, range.durationMs])}
            query={query}
            groupBy={monitor.group_by}
            range={range}
          />
        }
      >
        {query.source === "sql" ? (
          <>
            {/* The shared code block, run to the panel's edges, wrapped for the narrow column. */}
            <div className="-mx-5">
              <CodeBlock code={query.sql} isWrappedAtFirst />
            </div>
            {query.parameters.length > 0 && (
              <Facts className="pt-1">
                {query.parameters.map((parameter) => (
                  <Fact
                    key={parameter.name}
                    label={<span className="font-mono">{parameter.name}</span>}
                    isLabelWide
                    isData
                  >
                    {parameter.value}
                    <span className="font-sans text-xs text-muted-foreground">
                      {parameter.type}
                      {parameter.default === parameter.value
                        ? ", the default"
                        : `, default ${parameter.default}`}
                    </span>
                  </Fact>
                ))}
              </Facts>
            )}
          </>
        ) : (
          <Facts>
            <Fact label="Metric" isData>
              {query.value_name === null
                ? query.metric_id
                : `${query.metric_id} ${query.value_name}`}
            </Fact>
            {query.filters.map(({ dimension, value }) => (
              <Fact key={dimension} label={dimension} isData>
                {dimension === "model" ? (
                  <TruncatedText tip={value}>{modelName(value)}</TruncatedText>
                ) : (
                  value
                )}
              </Fact>
            ))}
            <Fact label="Group by">
              {groupBy === "" ? (
                <span className="text-xs text-muted-foreground">nothing, one series</span>
              ) : (
                groupBy
              )}
            </Fact>
          </Facts>
        )}
      </FactsSection>
      <FactsSection title="Condition">
        {condition.kind === "match" ? (
          <p className="pb-3 text-sm text-fg-1">
            {matchSentence(condition.severity, {
              keyColumns: monitor.group_by,
              isPerGroup: monitor.is_per_group,
            })}
          </p>
        ) : (
          <Facts>
            {SEVERITIES.flatMap((severity) => {
              const threshold = condition.thresholds[severity];
              if (threshold === null) return [];
              const Icon = SEVERITY_ICONS[severity];
              return [
                <Fact
                  key={severity}
                  label={
                    <span
                      className={cn(
                        "inline-flex items-center gap-1.5 text-fg-1",
                        severity === "critical" && "text-critical",
                      )}
                    >
                      <Icon
                        aria-hidden="true"
                        className={cn("size-3.5", severity === "warning" && "text-warning")}
                      />
                      {SEVERITY_LABELS[severity]}
                    </span>
                  }
                  isData
                >
                  {condition.comparison === "at_least" ? "≥" : "≤"}{" "}
                  {valueText(threshold.value, unit)}
                  <span className="font-sans text-xs text-muted-foreground">
                    resolves at {valueText(threshold.resolve_at ?? threshold.value, unit)}
                  </span>
                </Fact>,
              ];
            })}
            {condition.min_count > 0 && (
              <Fact label="Min samples" isData>
                {formatCount(condition.min_count)}
              </Fact>
            )}
          </Facts>
        )}
      </FactsSection>
      <FactsSection title="Schedule">
        {/* One string, so the sentence wraps as one run of text. */}
        <p className="pb-2 text-sm text-fg-1">
          {`Runs every ${secondsText(monitor.every_seconds)}; each run reads the ${secondsText(monitor.range_seconds)} ending ${delay}. ${trigger}${alerts}`}
        </p>
        <Facts>
          <Fact label="No data">{NO_DATA_LABELS[monitor.on_no_data]}</Fact>
        </Facts>
      </FactsSection>
    </Panel>
  );
}

function Recipients({ monitor }: { monitor: MonitorOutput }) {
  const query = useGetNotifications();
  if (query.status === "pending") return "Loading…";
  if (query.status === "error") return "Unavailable";
  const critical =
    monitor.condition.kind === "match"
      ? monitor.condition.severity === "critical"
      : monitor.condition.thresholds.critical != null;
  const names = query.data.data.destinations
    .filter((row) => row.alerts === "all" || (critical && row.alerts === "critical"))
    .map(destinationName);
  return names.length > 0 ? (
    names.join(", ")
  ) : (
    <>
      Nobody{" "}
      <Link to="/settings" hash="monitors-notifications" className="text-primary hover:underline">
        Add a destination
      </Link>
    </>
  );
}
