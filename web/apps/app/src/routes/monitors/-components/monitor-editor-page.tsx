import {
  getListMonitorsQueryOptions,
  useCompileMetric,
  useCreateMonitor,
  useDeleteMonitor,
  useListMonitors,
  useResetMonitor,
  useUpdateMonitor,
} from "@scry/api/endpoints/monitors/monitors";
import { useListMetrics } from "@scry/api/endpoints/metrics/metrics";
import { METRIC_REGISTRY } from "#/lib/time-zone";
import type { MetricInfoOutput, MonitorOutput } from "@scry/api/model";
import { useQueryClient } from "@tanstack/react-query";
import type { QueryClient } from "@tanstack/react-query";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Link, useNavigate } from "@tanstack/react-router";
import CheckIcon from "lucide-react/icons/check";
import RotateCcwIcon from "lucide-react/icons/rotate-ccw";
import Trash2Icon from "lucide-react/icons/trash-2";
import XIcon from "lucide-react/icons/x";
import { useRef, useState } from "react";
import { flushSync } from "react-dom";
import { Button } from "#/components/ui/button";
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
  DialogTrigger,
} from "#/components/ui/dialog";
import { FieldError } from "#/components/ui/field";
import { HeaderActions } from "#/components/shell/header-slots";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { invalidateMonitorReads } from "#/lib/monitor-reads";
import { errorInfo, problemFieldErrors } from "#/lib/problem";
import { failedPanel } from "#/lib/refresh-failure";
import { MonitorCrumbs } from "./monitor-crumbs";
import { MonitorForm } from "./monitor-form";
import {
  checkDraft,
  compileRequestOf,
  copyRequest,
  draftOf,
  EMPTY_SQL_QUERY,
  MONITOR_FIELDS,
  NEW_DRAFTS,
  withCompiledSql,
  withDefaultKey,
  withMetricRestored,
  withSql,
} from "./monitor-draft";
import type { MonitorDraft, MonitorField, MonitorKind, QuerySource } from "./monitor-draft";
import { MonitorBacktest } from "./monitor-backtest";
import { MonitorPreview, useSqlAnswer } from "./monitor-preview";
import type { SqlRun } from "./monitor-preview";

interface MonitorEditorPageProps {
  /** An existing monitor to edit by its id, or the kind a new monitor starts as. */
  target: { monitorId: string } | { newKind: MonitorKind };
  /** The moment the route loaded, in epoch milliseconds: the "now" the first preview reads at. */
  nowMs: number;
  /** SQL carried from the Query page when creating a monitor. */
  initialSql?: string | undefined;
  /** The Query page's relative range, in seconds. */
  initialRangeSeconds?: number | undefined;
}

/** The editor's place in the header bar after "Monitors": the monitor, then Edit; or New monitor. */
function EditorCrumbs({ monitor }: { monitor: MonitorOutput | null }) {
  return monitor === null ? (
    <MonitorCrumbs title="New monitor" crumbs={["New monitor"]} />
  ) : (
    <MonitorCrumbs
      title="Edit monitor"
      crumbs={[
        <TruncatedText
          key="monitor"
          render={
            <Link
              from="/monitors/$monitorId/edit"
              to="/monitors/$monitorId"
              params={{ monitorId: monitor.id }}
            />
          }
          className="hover:text-foreground"
        >
          {monitor.name}
        </TruncatedText>,
        "Edit",
      ]}
    />
  );
}

/**
 * The editor for a threshold monitor over a registry metric or SQL, or a match monitor over SQL,
 * new or edited: the form beside what the monitor would see now.
 */
export function MonitorEditorPage({
  target,
  nowMs,
  initialSql,
  initialRangeSeconds,
}: MonitorEditorPageProps) {
  const monitors = useListMonitors();
  const metrics = useListMetrics(METRIC_REGISTRY);

  const failed = [monitors, metrics].find((read) => read.status === "error");
  const shell = (state: PanelState, name: string | null) => (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <MonitorCrumbs title={name ?? "New monitor"} crumbs={[name ?? "New monitor"]} />
      <Panel title="Monitor" body="padded" state={state}>
        {null}
      </Panel>
    </main>
  );
  if (failed?.status === "error") {
    return shell(failedPanel(failed), null);
  }
  if (monitors.status !== "success" || metrics.status !== "success") {
    return shell({ status: "pending" }, null);
  }

  const allMonitors = monitors.data.data.monitors;
  const registry = metrics.data.data.metrics;
  if ("newKind" in target) {
    const initial = NEW_DRAFTS[target.newKind];
    return (
      <MonitorEditor
        key="new"
        monitor={null}
        initial={
          initialSql === undefined
            ? initial
            : withSql(
                {
                  ...initial,
                  rangeSeconds: initialRangeSeconds ?? initial.rangeSeconds,
                },
                initialSql,
              )
        }
        monitors={allMonitors}
        metrics={registry}
        nowMs={nowMs}
      />
    );
  }
  const monitor = allMonitors.find((candidate) => candidate.id === target.monitorId);
  if (monitor === undefined) {
    return shell({ status: "empty", message: "No monitor has this id." }, null);
  }
  return (
    <MonitorEditor
      key={monitor.id}
      monitor={monitor}
      initial={draftOf(monitor, registry)}
      monitors={allMonitors}
      metrics={registry}
      nowMs={nowMs}
    />
  );
}

interface MonitorEditorProps {
  /** The monitor being edited; null for a new one. */
  monitor: MonitorOutput | null;
  initial: MonitorDraft;
  /** Every monitor, whose names a copy avoids. */
  monitors: readonly MonitorOutput[];
  metrics: readonly MetricInfoOutput[];
  nowMs: number;
}

/**
 * `monitor`'s on/off switch and snooze as they are now. The Monitors page changes them without this
 * page, so the copy the page read when it opened may be behind.
 */
async function fetchSwitchAndSnooze(
  queryClient: QueryClient,
  monitor: MonitorOutput,
): Promise<Pick<MonitorOutput, "is_enabled" | "disabled_until">> {
  const { data } = await queryClient.query({ ...getListMonitorsQueryOptions(), staleTime: 0 });
  const { is_enabled: isEnabled, disabled_until: disabledUntil } =
    data.monitors.find(({ id }) => id === monitor.id) ?? monitor;
  return { is_enabled: isEnabled, disabled_until: disabledUntil };
}

/** The form's state and its saves, once the monitor and the registry have loaded. */
function MonitorEditor({ monitor, initial, monitors, metrics, nowMs }: MonitorEditorProps) {
  const queryClient = useQueryClient();
  const navigate = useNavigate();
  const [draft, setDraft] = useState(initial);
  const [errors, setErrors] = useState<ReadonlyMap<MonitorField, string>>(new Map());
  // Each save returns the refetch, so the page it leaves for shows the change.
  const refetch = () => invalidateMonitorReads(queryClient);
  const create = useCreateMonitor({ mutation: { onSuccess: refetch } });
  const update = useUpdateMonitor({ mutation: { onSuccess: refetch } });
  const remove = useDeleteMonitor({ mutation: { onSuccess: refetch } });
  const reset = useResetMonitor({ mutation: { onSuccess: refetch } });
  const duplicate = useCreateMonitor({ mutation: { onSuccess: refetch } });
  const compile = useCompileMetric();
  // The SQL the preview reads is the SQL as last run, not as typed.
  const [run, setRun] = useState<SqlRun>({
    sql: initial.query.source === "sql" ? initial.query.sql : "",
    runCount: 0,
  });
  // The preview a switch of the query's source mounts reads from the switch, not from the load.
  const [previewAtMs, setPreviewAtMs] = useState(nowMs);
  const sqlAnswer = useSqlAnswer(draft, run, previewAtMs);
  const columns = sqlAnswer.answer.data?.data.columns;
  // A new match monitor's key defaults once, from the first answer that has its columns, and never
  // after the person changed the key; a stored monitor's key, even none, is its own.
  const [isKeyDecided, setIsKeyDecided] = useState(monitor !== null);
  if (!isKeyDecided && draft.kind === "match" && columns !== undefined) {
    setIsKeyDecided(true);
    setDraft(withDefaultKey(draft, columns));
  }
  const formRef = useRef<HTMLFieldSetElement>(null);
  // The form's own check marks every field it refuses, and the focus goes to the first, so a
  // keyboard or screen reader user lands on what to fix rather than staying on Save.
  const refuse = (refused: ReadonlyMap<MonitorField, string>) => {
    flushSync(() => setErrors(refused));
    formRef.current?.querySelector<HTMLElement>("[aria-invalid=true]")?.focus();
  };
  const handleFailure = (failure: unknown) => {
    setErrors(problemFieldErrors(errorInfo(failure), { fields: MONITOR_FIELDS, form: "form" }));
  };
  const leave = () => {
    // A failed navigation renders in the route's error component.
    void navigate({ to: "/monitors" });
  };

  const handleChange = (next: MonitorDraft) => {
    if (compile.isPending && draft.kind === "match") return;
    if (JSON.stringify(next.groupBy) !== JSON.stringify(draft.groupBy)) setIsKeyDecided(true);
    setDraft(next);
    setErrors(new Map());
  };
  // A metric query reads as its compiled SQL, so the monitor reads what it read.
  const switchToSql = (kind: MonitorKind) => {
    const request = compileRequestOf(draft);
    if (request === null) {
      handleChange({ ...draft, kind, query: EMPTY_SQL_QUERY });
      return;
    }
    compile.mutate(
      { data: request },
      {
        onSuccess: ({ data: compiled }) => {
          // What was typed while it compiled stays: the answer reads only the query it was asked for.
          setDraft((current) =>
            JSON.stringify(compileRequestOf(current)) === JSON.stringify(request)
              ? withCompiledSql({ ...current, kind }, compiled, metrics)
              : current,
          );
          setErrors(new Map());
          setRun((current) => ({ ...current, sql: compiled.sql }));
          setPreviewAtMs(Date.now());
        },
        onError: handleFailure,
      },
    );
  };
  const handleQuerySource = (source: QuerySource) => {
    if (source === "metric") {
      // The SQL is gone, so the preview doesn't read it again.
      setRun((current) => ({ ...current, sql: "" }));
      setPreviewAtMs(Date.now());
      handleChange(withMetricRestored(draft, metrics));
      return;
    }
    switchToSql(draft.kind);
  };
  const handleKind = (kind: MonitorKind) => {
    handleChange({ ...draft, kind });
    if (kind === "match" && draft.query.source === "metric") {
      switchToSql(kind);
    }
  };
  const handleSave = () => {
    const checked = checkDraft(draft, metrics);
    if (checked.outcome === "invalid") {
      refuse(checked.errors);
      return;
    }
    const callbacks = { onSuccess: leave, onError: handleFailure };
    if (monitor === null) {
      create.mutate({ data: checked.request }, callbacks);
      return;
    }
    // A failed read shows in the form, as a failed save does.
    void fetchSwitchAndSnooze(queryClient, monitor).then(
      (switches) =>
        update.mutate(
          { monitorId: monitor.id, data: { ...checked.request, ...switches } },
          callbacks,
        ),
      handleFailure,
    );
  };
  const handleDuplicate = () => {
    const checked = checkDraft(draft, metrics);
    if (checked.outcome === "invalid") {
      refuse(checked.errors);
      return;
    }
    const names = new Set(monitors.map(({ name }) => name));
    duplicate.mutate(
      { data: copyRequest(checked.request, names) },
      {
        onSuccess: (response) => {
          // A failed navigation renders in the route's error component.
          void navigate({
            to: "/monitors/$monitorId/edit",
            params: { monitorId: response.data.id },
          });
        },
        onError: handleFailure,
      },
    );
  };

  const isBuiltin = monitor?.origin.kind === "builtin";
  const formError = errors.get("form");
  const cancelLink =
    monitor === null ? (
      <Link to="/monitors" />
    ) : (
      <Link to="/monitors/$monitorId" params={{ monitorId: monitor.id }} />
    );
  const cancel = (
    <Button size="icon-phone" aria-label="Cancel" nativeButton={false} render={cancelLink}>
      <XIcon aria-hidden="true" data-icon="inline-start" />
      <span className="max-sm:sr-only">Cancel</span>
    </Button>
  );
  const saveLabel = monitor === null ? "Create monitor" : "Save";
  const save = (
    <Button
      variant="primary"
      size="icon-phone"
      aria-label={saveLabel}
      loading={create.isPending || update.isPending}
      disabled={compile.isPending}
      onClick={handleSave}
    >
      <CheckIcon aria-hidden="true" data-icon="inline-start" />
      <span className="max-sm:sr-only">{saveLabel}</span>
    </Button>
  );
  return (
    <main className="flex min-w-0 flex-col section-gap page-grid">
      <EditorCrumbs monitor={monitor} />
      <HeaderActions>
        {compile.isPending && (
          <output className="text-xs text-muted-foreground">Preparing SQL…</output>
        )}
        {formError !== undefined && (
          <FieldError className="max-w-96">
            <TruncatedText>{formError}</TruncatedText>
          </FieldError>
        )}
        {/* A save keeps the switch as it is, and the form doesn't show it. */}
        {monitor?.is_enabled === false && formError === undefined && (
          <p className="text-xs text-muted-foreground">
            <span className="max-xl:hidden">This monitor is off, and saving leaves it off</span>
            {/* Two lines where the bar holds the crumbs and the buttons' labels in little room. */}
            <span className="block sm:max-md:w-min xl:hidden">Stays off</span>
          </p>
        )}
        {monitor !== null && monitor.origin.kind === "builtin" && monitor.origin.is_edited && (
          <Button
            loading={reset.isPending}
            onClick={() => {
              reset.mutate(
                { monitorId: monitor.id },
                {
                  onSuccess: () => {
                    // A failed navigation renders in the route's error component.
                    void navigate({
                      to: "/monitors/$monitorId",
                      params: { monitorId: monitor.id },
                    });
                  },
                  onError: handleFailure,
                },
              );
            }}
          >
            <RotateCcwIcon aria-hidden="true" data-icon="inline-start" />
            Reset to default
          </Button>
        )}
        {monitor !== null && !isBuiltin && (
          <DeleteMonitor
            name={monitor.name}
            isDeleting={remove.isPending}
            onDelete={() => {
              remove.mutate(
                { monitorId: monitor.id },
                { onSuccess: leave, onError: handleFailure },
              );
            }}
          />
        )}
        {cancel}
        {save}
      </HeaderActions>
      <div className="grid min-w-0 section-gap min-[1101px]:grid-cols-2">
        <fieldset
          ref={formRef}
          disabled={compile.isPending && draft.kind === "match"}
          className="flex min-w-0 flex-col section-gap"
        >
          <MonitorForm
            draft={draft}
            onChange={handleChange}
            errors={errors}
            metrics={metrics}
            isBuiltin={isBuiltin}
            isSetupMonitor={initial.category === "setup"}
            onDuplicate={handleDuplicate}
            isDuplicating={duplicate.isPending}
            onQuerySourceChange={handleQuerySource}
            onKindChange={handleKind}
            isCompiling={compile.isPending}
            columns={columns ?? []}
            onRun={() => {
              setRun(({ runCount }) => ({
                sql: draft.query.source === "sql" ? draft.query.sql : "",
                runCount: runCount + 1,
              }));
            }}
          />
        </fieldset>
        <div className="flex min-w-0 flex-col section-gap min-[1101px]:sticky min-[1101px]:top-top-bar">
          <MonitorPreview
            draft={draft}
            metrics={metrics}
            nowMs={previewAtMs}
            sqlAnswer={sqlAnswer}
          />
          <MonitorBacktest
            everySeconds={draft.everySeconds}
            draftKey={JSON.stringify(draft)}
            prepareRequest={() => {
              const checked = checkDraft(draft, metrics);
              if (checked.outcome === "invalid") {
                refuse(checked.errors);
                return null;
              }
              return checked.request;
            }}
          />
        </div>
      </div>
    </main>
  );
}

interface DeleteMonitorProps {
  name: string;
  isDeleting: boolean;
  onDelete: () => void;
}

/** A person's monitor's Delete button, which asks before it deletes. */
function DeleteMonitor({ name, isDeleting, onDelete }: DeleteMonitorProps) {
  return (
    <Dialog>
      <DialogTrigger
        render={<Button size="icon-phone" variant="danger" aria-label="Delete monitor" />}
      >
        <Trash2Icon aria-hidden="true" data-icon="inline-start" />
        <span className="max-sm:sr-only">Delete</span>
      </DialogTrigger>
      <DialogContent>
        <DialogHeader>
          <DialogTitle>Delete {name}?</DialogTitle>
          <DialogDescription>
            It stops running, and its alerts and history go with it. This can&apos;t be undone.
          </DialogDescription>
        </DialogHeader>
        <DialogFooter showCloseButton>
          <Button variant="primary" loading={isDeleting} onClick={onDelete}>
            Delete
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
