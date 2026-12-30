import { MonitorCategory, OnNoData } from "@scry/api/model";
import type { MetricInfoOutput, OnNoDataOutput, SeverityOutput } from "@scry/api/model";
import { noop } from "@tanstack/react-query";
import CalendarIcon from "lucide-react/icons/calendar";
import ChartLineIcon from "lucide-react/icons/chart-line";
import CopyIcon from "lucide-react/icons/copy";
import LockIcon from "lucide-react/icons/lock";
import PlayIcon from "lucide-react/icons/play";
import PlusIcon from "lucide-react/icons/plus";
import XIcon from "lucide-react/icons/x";
import { cn } from "cn";
import { createContext, use, useId, useState } from "react";
import type { ComponentProps, ReactElement, ReactNode } from "react";
import { SqlEditor } from "#/components/sql-editor/sql-editor";
import { HotkeyKeys } from "#/components/shell/hotkey-keys";
import { Badge } from "#/components/ui/badge";
import { Button } from "#/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from "#/components/ui/dialog";
import { FieldError } from "#/components/ui/field";
import { Input } from "#/components/ui/input";
import { InputGroup, InputGroupAddon, InputGroupInput } from "#/components/ui/input-group";
import { InfoTip } from "#/components/ui/info-tip";
import { Panel } from "#/components/ui/panel";
import {
  Select,
  SelectContent,
  SelectItem,
  SelectTrigger,
  SelectValue,
} from "#/components/ui/select";
import { Switch } from "#/components/ui/switch";
import { ToggleGroup, ToggleGroupItem } from "#/components/ui/toggle-group";
import { RUN_HOTKEY } from "#/lib/shortcuts";
import { SEVERITY_LABELS, monitorFilterLabel } from "#/lib/monitor-rows";
import {
  MATCH_OVER_METRIC,
  NO_DATA_LABELS,
  SEVERITIES,
  SEVERITY_ICONS,
  conditionClauses,
  matchSentence,
} from "./monitor-condition";
import {
  draftUnit,
  isSqlWritten,
  metricById,
  MONITOR_KINDS,
  metricValue,
  parsedCondition,
  secondsText,
  UNIT_SUFFIXES,
  wholeNumber,
  withMetric,
  withSql,
} from "./monitor-draft";
import type {
  LevelDraft,
  MonitorDraft,
  MonitorField,
  MonitorKind,
  QuerySource,
  SqlQueryDraft,
} from "./monitor-draft";

const NO_DATA_NOTES = {
  keep: "An open alert stays as it is.",
  resolve: "An open alert resolves.",
  alert: "A group with no row fires at the highest level.",
} as const satisfies Record<OnNoDataOutput, string>;

const EVERY_SECONDS = [60, 300, 900, 3600] as const;
const RANGE_SECONDS = [600, 1800, 3600, 21_600, 86_400] as const;

/** `presets` and `current`, once each, shortest first, so a saved value outside them still shows. */
function withCurrent(presets: readonly number[], current: number): number[] {
  const seconds = [...new Set([...presets, current])];
  seconds.sort((first, second) => first - second);
  return seconds;
}

type FieldRowProps = FieldRowLayout &
  // A label drawn as more than its words names the setting for its info tip in `name`.
  ({ label: string } | { label: ReactElement; name: string });

interface FieldRowLayout {
  /** What the setting does, in an info tip beside its label. */
  hint?: ReactNode;
  /** The API's or the form's complaint about this field. */
  error: string | null;
  /**
   * `setting` puts the control at the row's right end under a hairline; `query` sets it after a
   * short label, as a query's metric and groups read.
   */
  layout?: "setting" | "query";
  children: ReactNode;
}

/**
 * The id of the error under the row a control is in, or null when it has none; undefined outside
 * any row, which no control may be in.
 */
const ErrorIdContext = createContext<string | null | undefined>(undefined);

/** The id of the error under the row this control is in, which it names as its description. */
function useErrorId(): string | undefined {
  const errorId = use(ErrorIdContext);
  if (errorId === undefined)
    throw new Error("a form control belongs in a row that holds its error");
  return errorId ?? undefined;
}

/**
 * A form row under a hairline: its label on the left and its control at the right end, from a
 * phone's width up, then its hint and error across both. A panel's first row sits under its head
 * with no hairline.
 */
function FieldRow(props: FieldRowProps) {
  const { label, hint, error, layout = "setting", children } = props;
  const name = "name" in props ? props.name : props.label;
  const errorId = useId();
  return (
    // 44px rows, so a 28px control has 8px above and below, in a flush panel, so the last row
    // ends on the section's edge. A row's rule runs to both edges of its panel, as a list's do.
    // On a phone the label, as tall as its info button, stacks over a control slot as tall as an
    // input, so every stacked row is 72px too.
    <div className="row-rule flex min-h-11 flex-wrap items-center gap-x-3 gap-y-1 px-5 py-2 text-sm">
      <span
        className={cn(
          "flex min-h-6 min-w-0 items-center gap-0.5",
          layout === "query"
            ? "w-24 shrink-0 text-xs text-muted-foreground max-sm:w-full"
            : "flex-1",
        )}
      >
        {label}
        {hint !== undefined && hint !== null && (
          <InfoTip label={`About ${name.toLowerCase()}`}>{hint}</InfoTip>
        )}
      </span>
      <div
        className={cn(
          "flex min-h-7 min-w-0 flex-wrap items-center gap-1.5",
          layout === "setting" && "justify-end max-sm:basis-full max-sm:justify-start",
        )}
      >
        <ErrorIdContext value={error === null ? null : errorId}>{children}</ErrorIdContext>
      </div>
      {error !== null && (
        <FieldError id={errorId} className="basis-full">
          {error}
        </FieldError>
      )}
    </div>
  );
}

/** `metrics` with those about scry's own pipeline after those about the agents' work. */
function metricsByUse(metrics: readonly MetricInfoOutput[]): MetricInfoOutput[] {
  const isPipeline = (metric: MetricInfoOutput) => metric.id.startsWith("pipeline.");
  return [...metrics.filter((metric) => !isPipeline(metric)), ...metrics.filter(isPipeline)];
}

/** A text input in a form row, described by the row's error. */
function FieldInput(props: ComponentProps<typeof Input>) {
  return <Input aria-describedby={useErrorId()} {...props} />;
}

/** A select's trigger in a form row, described by the row's error. */
function FieldSelectTrigger(props: ComponentProps<typeof SelectTrigger>) {
  return <SelectTrigger aria-describedby={useErrorId()} {...props} />;
}

interface NumberInputProps {
  label: string;
  value: string;
  /** What follows the number, such as its unit; null for none. */
  suffix: string | null;
  isInvalid: boolean;
  isDisabled?: boolean;
  onChange: (value: string) => void;
}

/** A text input for a number with its unit after it. */
function NumberInput({ label, value, suffix, isInvalid, isDisabled, onChange }: NumberInputProps) {
  return (
    <InputGroup className="w-19">
      <InputGroupInput
        variant="numeric"
        aria-label={label}
        aria-describedby={useErrorId()}
        aria-invalid={isInvalid || undefined}
        inputMode="decimal"
        disabled={isDisabled === true}
        value={value}
        onChange={(event) => {
          onChange(event.target.value);
        }}
      />
      {suffix !== null && <InputGroupAddon align="inline-end">{suffix}</InputGroupAddon>}
    </InputGroup>
  );
}

interface SegmentsProps<T extends string> {
  label: string;
  /** The segments in order, each a value and its words, and whether it can be pressed. */
  options: ReadonlyArray<{
    readonly value: T;
    readonly text: string;
    readonly isDisabled?: boolean;
  }>;
  value: T;
  isDisabled?: boolean;
  onChange: (value: T) => void;
}

/** A segmented control that always has one segment pressed. */
function Segments<T extends string>({
  label,
  options,
  value,
  isDisabled,
  onChange,
}: SegmentsProps<T>) {
  return (
    <ToggleGroup
      variant="segmented"
      aria-label={label}
      disabled={isDisabled === true}
      className="max-w-full flex-wrap"
      value={[value]}
      onValueChange={([pressed]) => {
        const next = options.find((option) => option.value === pressed);
        if (next !== undefined) onChange(next.value);
      }}
    >
      {options.map((option) => (
        <ToggleGroupItem
          key={option.value}
          value={option.value}
          disabled={option.isDisabled === true}
        >
          {option.text}
        </ToggleGroupItem>
      ))}
    </ToggleGroup>
  );
}

/** Each kind's name, and what it says the kind does, in its row's tip. */
const KIND_CARDS = {
  threshold: {
    name: "Threshold",
    says: "Fires per group while its value crosses a line",
  },
  match: { name: "Match", says: "Fires once for each row the query returns" },
} as const satisfies Record<MonitorKind, { name: string; says: string }>;

/** The "one alert per" switch in each kind's words: what it is called, and what each state does. */
const PER_GROUP_WORDS = {
  threshold: {
    label: "One alert per group",
    on: "Each crossing group gets its own alert and its own inbox item.",
    off: "One alert covers every crossing group.",
  },
  match: {
    label: "One alert per key",
    on: "Each distinct key gets its own alert and its own inbox item.",
    off: "One alert covers every row, open while any row returns.",
  },
} as const satisfies Record<MonitorKind, { label: string; on: string; off: string }>;

interface LevelRowProps {
  severity: SeverityOutput;
  /** Null while the monitor has no such level. */
  level: LevelDraft | null;
  comparison: MonitorDraft["comparison"];
  suffix: string | null;
  errors: ReadonlyMap<MonitorField, string>;
  /** Null when this is the monitor's only level, which can't be removed. */
  onRemove: (() => void) | null;
  onChange: (level: LevelDraft | null) => void;
}

/** A severity's name beside its icon, red for critical, with an amber icon for warning. */
function SeverityLabel({ severity }: { severity: SeverityOutput }) {
  const Icon = SEVERITY_ICONS[severity];
  return (
    <span
      className={cn(
        "inline-flex items-center gap-1.5 text-xs",
        severity === "critical" ? "text-critical" : "text-fg-1",
      )}
    >
      <Icon
        aria-hidden="true"
        className={cn("size-3.5", severity === "warning" && "text-warning")}
      />
      {SEVERITY_LABELS[severity]}
    </span>
  );
}

/** One level's row: where it crosses and where it stops, with a button to take it away. */
function LevelRow({
  severity,
  level,
  comparison,
  suffix,
  errors,
  onRemove,
  onChange,
}: LevelRowProps) {
  const label = SEVERITY_LABELS[severity];
  if (level === null) {
    return (
      <FieldRow
        label={<SeverityLabel severity={severity} />}
        name={label}
        error={null}
        {...(severity === "warning"
          ? { hint: "Optional: an earlier, quieter step before Critical." }
          : {})}
      >
        <Button
          variant="ghost"
          // The glyphs, not the hover box, end on the content edge.
          className="-mr-2.5"
          onClick={() => {
            onChange({ value: "", resolveAt: "" });
          }}
        >
          <PlusIcon aria-hidden="true" data-icon="inline-start" />
          Add {label.toLowerCase()}
        </Button>
      </FieldRow>
    );
  }
  const valueError = errors.get(`condition/thresholds/${severity}/value`);
  const resolveError = errors.get(`condition/thresholds/${severity}/resolve_at`);
  const errorText = [valueError, resolveError].filter((error) => error !== undefined).join("; ");
  return (
    <FieldRow
      label={<SeverityLabel severity={severity} />}
      name={label}
      error={errorText === "" ? null : errorText}
    >
      {/* Each input stays with its words, so a phone wraps the pair, never the words from it. */}
      <span className="flex items-center gap-1.5">
        <span aria-hidden="true" className="text-xs text-muted-foreground">
          {comparison === "at_least" ? "≥" : "≤"}
        </span>
        <NumberInput
          label={`${label} value`}
          value={level.value}
          suffix={suffix}
          isInvalid={valueError !== undefined}
          onChange={(value) => {
            onChange({ ...level, value });
          }}
        />
      </span>
      <span className="flex items-center gap-1.5">
        <span className="text-xs whitespace-nowrap text-muted-foreground">resolves at</span>
        <NumberInput
          label={`${label} resolves at`}
          value={level.resolveAt}
          suffix={suffix}
          isInvalid={resolveError !== undefined}
          onChange={(resolveAt) => {
            onChange({ ...level, resolveAt });
          }}
        />
      </span>
      {onRemove !== null && (
        <Button
          variant="ghost"
          size="icon"
          className="-mr-1.5"
          aria-label={`Remove the ${label.toLowerCase()} level`}
          onClick={onRemove}
        >
          <XIcon aria-hidden="true" />
        </Button>
      )}
    </FieldRow>
  );
}

/** The condition in words under its rows, as the alert will read it, in a form row's box. */
function ConditionSay({ children }: { children: ReactNode }) {
  return (
    <div className="row-rule flex min-h-11 items-center px-5 py-2 text-sm text-fg-1">
      <p>{children}</p>
    </div>
  );
}

interface MonitorFormProps {
  draft: MonitorDraft;
  onChange: (draft: MonitorDraft) => void;
  errors: ReadonlyMap<MonitorField, string>;
  metrics: readonly MetricInfoOutput[];
  /**
   * Whether the monitor is scry's own, whose definition is fixed: only a threshold monitor's levels,
   * a SQL monitor's parameters, and the schedule and no-data setting change, and "Duplicate to edit"
   * makes a copy that is a person's.
   */
  isBuiltin: boolean;
  /**
   * Whether the monitor was a setup monitor when it opened. Setup names a harness setting this
   * form can't set, so only such a monitor, which keeps its setting, can be one.
   */
  isSetupMonitor: boolean;
  onDuplicate: () => void;
  isDuplicating: boolean;
  /**
   * Switches what the monitor reads. The form asks before it drops SQL a person wrote; a switch to
   * SQL waits on the compiled SQL, which `isCompiling` says.
   */
  onQuerySourceChange: (source: QuerySource) => void;
  /** Switches the monitor's kind; a match monitor reads SQL, so a metric query is compiled first. */
  onKindChange: (kind: MonitorKind) => void;
  isCompiling: boolean;
  /** The columns of the latest answer of the preview, which a match monitor's key is picked from. */
  columns: readonly string[];
  /** Reads the preview with the SQL as it is now: the SQL editor's Mod-Enter and Run. */
  onRun: () => void;
}

/** The monitor's four sections: what it is, what it reads, when it alerts and when it runs. */
export function MonitorForm({
  draft,
  onChange,
  errors,
  metrics,
  isBuiltin,
  isSetupMonitor,
  onDuplicate,
  isDuplicating,
  onQuerySourceChange,
  onKindChange,
  isCompiling,
  columns,
  onRun,
}: MonitorFormProps) {
  const [isAskingToDiscard, setIsAskingToDiscard] = useState(false);
  const { query } = draft;
  const metric = metricById(metrics, query.source === "metric" ? query.metricId : "");
  const unit = draftUnit(draft, metrics);
  const suffix = unit === null ? null : UNIT_SUFFIXES[unit];
  const change = (changes: Partial<MonitorDraft>) => {
    onChange({ ...draft, ...changes });
  };
  const levelCount = [draft.critical, draft.warning].filter((level) => level !== null).length;
  const clauses = conditionClauses(parsedCondition(draft, unit), unit);
  const delaySeconds = wholeNumber(draft.delaySeconds);
  // SQL or parameter values a person wrote are lost on the way back to the metric, so that asks first.
  const handleQuerySource = (source: QuerySource) => {
    if (source === "metric" && query.source === "sql" && isSqlWritten(query)) {
      setIsAskingToDiscard(true);
    } else {
      onQuerySourceChange(source);
    }
  };

  return (
    <div className="flex min-w-0 flex-col section-gap">
      <Panel
        title="Monitor"
        body="flush"
        state={{ status: "success" }}
        actions={isBuiltin ? <Badge>Built in</Badge> : undefined}
      >
        <FieldRow label="Name" error={errors.get("name") ?? null}>
          <FieldInput
            aria-label="Name"
            className="w-80 max-sm:w-full"
            placeholder="What this monitor watches"
            aria-invalid={errors.has("name") || undefined}
            disabled={isBuiltin}
            value={draft.name}
            onChange={(event) => {
              change({ name: event.target.value });
            }}
          />
        </FieldRow>
        <FieldRow label="Kind" hint={KIND_CARDS[draft.kind].says} error={null}>
          <Segments
            label="Kind"
            options={MONITOR_KINDS.map((kind) => ({ value: kind, text: KIND_CARDS[kind].name }))}
            value={draft.kind}
            isDisabled={isBuiltin || isCompiling}
            onChange={onKindChange}
          />
        </FieldRow>
        <FieldRow label="Category" error={errors.get("category") ?? null}>
          <Segments
            label="Category"
            options={MonitorCategory.options
              .filter((category) => category !== "setup" || isSetupMonitor)
              .map((value) => ({ value, text: monitorFilterLabel(value) }))}
            value={draft.category}
            isDisabled={isBuiltin}
            onChange={(category) => {
              change({ category });
            }}
          />
        </FieldRow>
      </Panel>

      <Panel
        title="Query"
        body="flush"
        state={{ status: "success" }}
        // A match monitor reads SQL: what a metric returns for every group would fire for all.
        info={
          <InfoTip label="About the query">
            {query.source === "sql"
              ? "One ClickHouse SELECT over the records views."
              : "A registry metric, the one charts and the API read."}
          </InfoTip>
        }
        actions={
          draft.kind === "match" && query.source === "sql" ? null : (
            <Segments
              label="Query"
              options={[
                { value: "metric", text: "Metric" },
                { value: "sql", text: "SQL" },
              ]}
              value={query.source}
              isDisabled={isBuiltin || isCompiling}
              onChange={handleQuerySource}
            />
          )
        }
      >
        {query.source === "sql" ? (
          <SqlQuery
            draft={draft}
            query={query}
            onChange={onChange}
            errors={errors}
            isBuiltin={isBuiltin}
            onRun={onRun}
          />
        ) : (
          <div className="flex flex-col">
            <FieldRow
              label="Metric"
              layout="query"
              error={errors.get("query/metric_id") ?? null}
              hint={metric?.description}
            >
              {isBuiltin ? (
                <code className="font-mono text-xs">{query.metricId}</code>
              ) : (
                <Select
                  value={query.metricId === "" ? null : query.metricId}
                  onValueChange={(id) => {
                    const picked = metrics.find((candidate) => candidate.id === id);
                    if (picked !== undefined) onChange(withMetric(draft, picked));
                  }}
                >
                  <FieldSelectTrigger
                    aria-label="Metric"
                    aria-invalid={errors.has("query/metric_id") || undefined}
                    size="default"
                  >
                    <ChartLineIcon aria-hidden="true" />
                    <SelectValue variant="id" placeholder="Pick a metric" />
                  </FieldSelectTrigger>
                  <SelectContent align="start" alignItemWithTrigger={false}>
                    {metricsByUse(metrics).map((option) => (
                      <SelectItem key={option.id} value={option.id} aria-label={option.id}>
                        <span className="flex w-72 flex-col py-1 sm:w-140">
                          <span className="font-mono text-xs">{option.id}</span>
                          <span className="truncate text-xs text-muted-foreground">
                            {option.description}
                          </span>
                        </span>
                      </SelectItem>
                    ))}
                  </SelectContent>
                </Select>
              )}
            </FieldRow>
            {metric !== undefined && metric.values.length > 1 && (
              <FieldRow
                label="Value"
                layout="query"
                error={errors.get("query/value_name") ?? null}
                hint={metricValue(metric, query.valueName)?.description}
              >
                <Segments
                  label="Value"
                  options={metric.values.map(({ name }) => ({ value: name, text: name }))}
                  value={query.valueName ?? ""}
                  isDisabled={isBuiltin}
                  onChange={(valueName) => {
                    onChange({ ...draft, query: { ...query, valueName } });
                  }}
                />
              </FieldRow>
            )}
            {metric !== undefined && (
              <FieldRow
                label="Group by"
                layout="query"
                error={errors.get("group_by") ?? null}
                hint="One alert for each combination that crosses."
              >
                <ToggleGroup
                  variant="segmented"
                  multiple
                  aria-label="Group by"
                  disabled={isBuiltin}
                  value={[...draft.groupBy]}
                  onValueChange={(pressed) => {
                    change({
                      groupBy: metric.dimensions
                        .map(({ name }) => name)
                        .filter((name) => pressed.includes(name)),
                    });
                  }}
                  className="flex-wrap"
                >
                  {metric.dimensions.map(({ name, is_required: isRequired }) => (
                    <ToggleGroupItem key={name} value={name} disabled={isRequired}>
                      {name}
                    </ToggleGroupItem>
                  ))}
                </ToggleGroup>
              </FieldRow>
            )}
            {query.filters.length > 0 && (
              <FieldRow label="Only" layout="query" error={null}>
                <span className="flex flex-wrap gap-1">
                  {query.filters.map(({ dimension, value }) => (
                    <Badge key={`${dimension}:${value}`}>
                      {dimension} = {value}
                    </Badge>
                  ))}
                </span>
              </FieldRow>
            )}
          </div>
        )}
        {isBuiltin && (
          <div className="row-rule flex min-h-11 flex-wrap items-center gap-3 px-5 py-2 text-xs text-muted-foreground">
            <LockIcon aria-hidden="true" className="size-3.5 shrink-0 text-muted-foreground" />
            <p className="min-w-0 flex-1">
              A built-in monitor&apos;s query is fixed. Duplicate it to change it.
            </p>
            <Button loading={isDuplicating} onClick={onDuplicate}>
              <CopyIcon aria-hidden="true" data-icon="inline-start" />
              Duplicate to edit
            </Button>
          </div>
        )}
      </Panel>

      {draft.kind === "match" ? (
        <MatchCondition draft={draft} columns={columns} isBuiltin={isBuiltin} onChange={onChange} />
      ) : (
        <Panel title="Condition" body="flush" state={{ status: "success" }}>
          <FieldRow label="Fires when the value is" error={null}>
            <Segments
              label="Fires when the value is"
              options={[
                { value: "at_least", text: "At least" },
                { value: "at_most", text: "At most" },
              ]}
              value={draft.comparison}
              isDisabled={isBuiltin}
              onChange={(comparison) => {
                change({ comparison });
              }}
            />
          </FieldRow>
          {SEVERITIES.map((severity) => (
            <LevelRow
              key={severity}
              severity={severity}
              level={draft[severity]}
              comparison={draft.comparison}
              suffix={suffix}
              errors={errors}
              onRemove={
                levelCount > 1
                  ? () => {
                      change({ [severity]: null });
                    }
                  : null
              }
              onChange={(level) => {
                change({ [severity]: level });
              }}
            />
          ))}
          <FieldRow
            label="Minimum samples"
            error={errors.get("condition/min_count") ?? null}
            hint="A group fires only with this many samples, so one odd sample can't fire it."
          >
            <NumberInput
              label="Minimum samples"
              value={draft.minCount}
              suffix={null}
              isInvalid={errors.has("condition/min_count")}
              isDisabled={isBuiltin}
              onChange={(minCount) => {
                change({ minCount });
              }}
            />
          </FieldRow>
          {clauses.length > 0 && (
            <ConditionSay>
              {clauses.map(({ severity, text }) => (
                <span key={severity}>
                  <b className="font-medium text-foreground">{SEVERITY_LABELS[severity]}</b> {text}
                  .{" "}
                </span>
              ))}
            </ConditionSay>
          )}
        </Panel>
      )}

      <Panel title="Schedule and no data" body="flush" state={{ status: "success" }}>
        <FieldRow label="Runs every" error={errors.get("every_seconds") ?? null}>
          <Segments
            label="Runs every"
            options={withCurrent(EVERY_SECONDS, draft.everySeconds).map((seconds) => ({
              value: String(seconds),
              text: secondsText(seconds),
            }))}
            value={String(draft.everySeconds)}
            onChange={(seconds) => {
              change({ everySeconds: Number(seconds) });
            }}
          />
        </FieldRow>
        <FieldRow label="Each run reads" error={errors.get("range_seconds") ?? null}>
          <Segments
            label="Each run reads"
            options={withCurrent(RANGE_SECONDS, draft.rangeSeconds).map((seconds) => ({
              value: String(seconds),
              text: secondsText(seconds),
            }))}
            value={String(draft.rangeSeconds)}
            onChange={(seconds) => {
              change({ rangeSeconds: Number(seconds) });
            }}
          />
        </FieldRow>
        <FieldRow
          label="Delay"
          error={errors.get("delay_seconds") ?? null}
          hint={`Each run reads the ${secondsText(draft.rangeSeconds)} ending ${delaySeconds === null ? "the delay" : `${delaySeconds} s`} before it. The delay lets late exports land first.`}
        >
          <NumberInput
            label="Delay"
            value={draft.delaySeconds}
            suffix="s"
            isInvalid={errors.has("delay_seconds")}
            onChange={(delaySecondsText) => {
              change({ delaySeconds: delaySecondsText });
            }}
          />
        </FieldRow>
        <FieldRow
          label="Fire after"
          error={
            [errors.get("trigger_after_runs"), errors.get("trigger_from_runs")]
              .filter((error) => error !== undefined)
              .join("; ") || null
          }
        >
          <span className="flex flex-wrap items-center gap-2 text-xs text-muted-foreground">
            <FieldInput
              aria-label="Runs that must cross"
              aria-invalid={errors.has("trigger_after_runs") || undefined}
              inputMode="numeric"
              value={draft.triggerAfterRuns}
              onChange={(event) => {
                change({ triggerAfterRuns: event.target.value });
              }}
              className="w-14 text-right"
            />
            of the last
            <FieldInput
              aria-label="Runs considered"
              aria-invalid={errors.has("trigger_from_runs") || undefined}
              inputMode="numeric"
              value={draft.triggerFromRuns}
              onChange={(event) => {
                change({ triggerFromRuns: event.target.value });
              }}
              className="w-14 text-right"
            />
            runs
          </span>
        </FieldRow>
        <FieldRow
          label="When a run has no rows"
          error={null}
          hint={
            draft.kind === "match" && draft.onNoData === "alert"
              ? "The monitor itself fires, at its severity."
              : NO_DATA_NOTES[draft.onNoData]
          }
        >
          <Segments
            label="When a run has no rows"
            options={OnNoData.options.map((value) => ({ value, text: NO_DATA_LABELS[value] }))}
            value={draft.onNoData}
            onChange={(onNoData) => {
              change({ onNoData });
            }}
          />
        </FieldRow>
        <FieldRow
          label={PER_GROUP_WORDS[draft.kind].label}
          error={null}
          hint={draft.isPerGroup ? PER_GROUP_WORDS[draft.kind].on : PER_GROUP_WORDS[draft.kind].off}
        >
          <Switch
            aria-label={PER_GROUP_WORDS[draft.kind].label}
            disabled={isBuiltin}
            checked={draft.isPerGroup}
            onCheckedChange={(isPerGroup) => {
              change({ isPerGroup });
            }}
          />
        </FieldRow>
      </Panel>

      <Dialog open={isAskingToDiscard} onOpenChange={setIsAskingToDiscard}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Discard the SQL?</DialogTitle>
            <DialogDescription>
              Going back to the metric drops the SQL and the parameter values you changed, which
              can&apos;t be rebuilt from it. Copy the SQL first to keep it.
            </DialogDescription>
          </DialogHeader>
          <DialogFooter showCloseButton>
            <Button
              onClick={() => {
                // A refused clipboard write leaves the SQL in the editor, to select by hand.
                void navigator.clipboard
                  .writeText(query.source === "sql" ? query.sql : "")
                  .catch(noop);
              }}
            >
              <CopyIcon aria-hidden="true" data-icon="inline-start" />
              Copy SQL
            </Button>
            <Button
              variant="primary"
              onClick={() => {
                setIsAskingToDiscard(false);
                onQuerySourceChange("metric");
              }}
            >
              Discard and use the metric
            </Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </div>
  );
}

interface MatchConditionProps {
  draft: MonitorDraft;
  /** The columns of the preview's latest answer. */
  columns: readonly string[];
  isBuiltin: boolean;
  onChange: (draft: MonitorDraft) => void;
}

/**
 * A match monitor's condition: the severity of its alerts and the key columns that tell them
 * apart, picked from the preview's columns. A built-in monitor's severity and key are fixed.
 */
function MatchCondition({ draft, columns, isBuiltin, onChange }: MatchConditionProps) {
  // A key the answer lacks still shows, so a monitor read before its first answer does too.
  const keyChoices = [...columns, ...draft.groupBy.filter((name) => !columns.includes(name))];
  return (
    <Panel title="Condition" body="flush" state={{ status: "success" }}>
      <FieldRow label="Severity" error={null}>
        <Segments
          label="Severity"
          options={SEVERITIES.map((value) => ({ value, text: SEVERITY_LABELS[value] }))}
          value={draft.matchSeverity}
          isDisabled={isBuiltin}
          onChange={(matchSeverity) => {
            onChange({ ...draft, matchSeverity });
          }}
        />
      </FieldRow>
      <FieldRow
        label="Key columns"
        error={null}
        hint={
          draft.isPerGroup
            ? "One alert per distinct key; a key resolves when it stops matching."
            : "One alert covers every row, so the key doesn't split alerts."
        }
      >
        {keyChoices.length === 0 ? (
          <span className="text-xs text-muted-foreground">
            {draft.query.source === "metric"
              ? MATCH_OVER_METRIC
              : "Run the query to list its columns."}
          </span>
        ) : (
          <ToggleGroup
            variant="segmented"
            multiple
            aria-label="Key columns"
            disabled={isBuiltin}
            value={[...draft.groupBy]}
            onValueChange={(pressed) => {
              // The keys already chosen keep their order, which an alert's key is told apart by;
              // a newly pressed one goes last.
              onChange({
                ...draft,
                groupBy: [
                  ...draft.groupBy.filter((name) => pressed.includes(name)),
                  ...pressed.filter((name) => !draft.groupBy.includes(name)),
                ],
              });
            }}
            className="flex-wrap"
          >
            {keyChoices.map((name) => (
              <ToggleGroupItem key={name} value={name}>
                {name}
              </ToggleGroupItem>
            ))}
          </ToggleGroup>
        )}
      </FieldRow>
      <ConditionSay>
        {matchSentence(draft.matchSeverity, {
          keyColumns: draft.groupBy,
          isPerGroup: draft.isPerGroup,
        })}
      </ConditionSay>
    </Panel>
  );
}

interface SqlQueryProps {
  draft: MonitorDraft;
  /** The draft's query, which is SQL. */
  query: SqlQueryDraft;
  onChange: (draft: MonitorDraft) => void;
  errors: ReadonlyMap<MonitorField, string>;
  isBuiltin: boolean;
  onRun: () => void;
}

/**
 * A SQL monitor's query: the editor, full width, with Run under it; for a threshold monitor, the
 * columns of its rows that name its groups; and a value for each placeholder of its SQL. A built-in monitor's SQL is fixed,
 * and its parameters' values change.
 */
function SqlQuery({ draft, query, onChange, errors, isBuiltin, onRun }: SqlQueryProps) {
  const { parameters } = query;
  return (
    <div className="flex flex-col">
      {/* The editor and its run bar run edge to edge across the card; the editor starts on the
          title's rule, the only line above it. */}
      <div>
        <SqlEditor
          value={query.sql}
          onChange={(sql) => {
            onChange(withSql(draft, sql));
          }}
          onRun={onRun}
          isReadOnly={isBuiltin}
          label="SQL"
          error={errors.get("query/sql") ?? null}
        />
      </div>
      <div className="row-rule flex min-h-11 flex-wrap items-center gap-3 px-5 py-2 text-xs text-muted-foreground">
        <CalendarIcon aria-hidden="true" className="size-3.5 shrink-0" />
        <span className="min-w-0 flex-1">
          {draft.kind === "match" ? (
            "reads the rows in the preview. Each row it returns opens an alert, so return the columns that name it."
          ) : (
            <>
              reads the groups in the preview. Return a <code className="font-mono">value</code>{" "}
              column, a <code className="font-mono">samples</code> column for a minimum, and the
              columns that name a group.
            </>
          )}
        </span>
        <HotkeyKeys hotkey={RUN_HOTKEY} />
        <Button onClick={onRun}>
          <PlayIcon aria-hidden="true" data-icon="inline-start" />
          Run
        </Button>
      </div>
      {/* A match monitor picks its key from the preview's columns, in its condition. */}
      {draft.kind === "threshold" && (
        <FieldRow
          label="Group by"
          error={errors.get("group_by") ?? null}
          hint="The columns of its rows that name a group, separated by commas. None reads the rows as one group."
        >
          {/* Uncontrolled, so a comma typed after a name stays while the groups read as names. */}
          <FieldInput
            aria-label="Group by"
            className="w-50"
            disabled={isBuiltin}
            defaultValue={draft.groupBy.join(", ")}
            onChange={(event) => {
              onChange({
                ...draft,
                groupBy: event.target.value
                  .split(",")
                  .map((name) => name.trim())
                  .filter((name) => name !== ""),
              });
            }}
          />
        </FieldRow>
      )}
      {parameters.map((parameter) => (
        <FieldRow
          key={parameter.name}
          label={
            <code className="font-mono text-xs">{`{${parameter.name}:${parameter.type}}`}</code>
          }
          name={`the ${parameter.name} parameter`}
          error={null}
          hint={`${parameter.type}${parameter.default === "" ? "" : `, default ${parameter.default}`}. A typed placeholder in the SQL; change the value without touching the SQL.`}
        >
          <FieldInput
            aria-label={`${parameter.name} value`}
            className={parameter.type === "String" ? "w-50" : "w-24"}
            value={parameter.value}
            onChange={(event) => {
              onChange({
                ...draft,
                query: {
                  ...query,
                  parameters: parameters.map((candidate) =>
                    candidate.name === parameter.name
                      ? { ...candidate, value: event.target.value }
                      : candidate,
                  ),
                },
              });
            }}
          />
        </FieldRow>
      ))}
    </div>
  );
}
