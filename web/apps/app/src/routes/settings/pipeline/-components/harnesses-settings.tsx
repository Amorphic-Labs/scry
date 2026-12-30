import { StreamNames } from "./source-cell";
import { useHarnesses } from "@scry/api/endpoints/pipeline-health/pipeline-health";
import { useLag } from "@scry/api/endpoints/pipeline/pipeline";
import type { HarnessStatusOutput, PipelineLagOutput } from "@scry/api/model";
import { cn } from "cn";
import ChevronRightIcon from "lucide-react/icons/chevron-right";
import { useState } from "react";
import type { ReactNode } from "react";
import { NO_VALUE } from "#/components/charts/format";
import { Badge } from "#/components/ui/badge";
import { WarningTip } from "#/components/ui/info-tip";
import { RefreshWarning } from "#/components/refresh-warning";
import { CodeBlock } from "#/components/ui/code-block";
import { HarnessBadge } from "#/components/ui/harness-badge";
import { PanelError } from "#/components/ui/panel-error";
import { Skeleton } from "#/components/ui/skeleton";
import { Status } from "#/components/ui/status";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { CardTitle } from "#/components/ui/hover-card";
import { isHarness } from "#/lib/harness";
import { failedPanel } from "#/lib/refresh-failure";
import { LastReceived } from "./last-received";

/** Why a version is marked untested, in the API's words. */
const UNTESTED_TIP =
  "Newer than the newest version of its range scry was tested with, or its range has none";

/** Why a version that couldn't be read is marked untested. */
const UNREAD_TIP = "Its version couldn't be read, so scry can't tell whether it was tested";

/** The mark on a version scry wasn't tested with, with why in a tip. */
function UntestedBadge({ tip }: { tip: string }) {
  return (
    <Tooltip>
      <TooltipTrigger render={<Badge variant="warning" />}>
        Untested
        <span className="sr-only">: {tip}</span>
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>Untested version</CardTitle>
        <p className="max-w-72">{tip}</p>
      </TooltipContent>
    </Tooltip>
  );
}

/**
 * An installed harness's version in the mono face, marked when scry wasn't tested with
 * it or it couldn't be read; a dash for a harness that isn't installed.
 */
function VersionCell({ install }: { install: HarnessStatusOutput["install"] }) {
  if (install.kind === "absent") return <span className="text-xs">{NO_VALUE}</span>;
  const { version } = install;
  return (
    <span className="inline-flex items-center gap-1.5">
      <span className={cn("text-xs tabular-nums", version === null && "text-muted-foreground")}>
        {version?.text ?? "unknown"}
      </span>
      {version === null && <UntestedBadge tip={UNREAD_TIP} />}
      {version?.is_untested === true && <UntestedBadge tip={UNTESTED_TIP} />}
    </span>
  );
}

/**
 * When the newest of `streams` last received a raw row, measured at `nowMs`: "never" when the lag
 * names none of them and read every raw table, a dash until the lag loads or when a table it
 * couldn't read may hold them.
 */
function HarnessLastReceived({
  streams,
  lag,
  nowMs,
}: {
  streams: readonly string[];
  lag: PipelineLagOutput | null;
  nowMs: number;
}) {
  const rowTimes = (lag?.freshness ?? [])
    .filter((row) => streams.includes(row.stream))
    .map((row) => Date.parse(row.newest));
  if (lag !== null && rowTimes.length === 0 && lag.freshness_errors.length === 0) {
    return <span className="text-muted-foreground">never</span>;
  }
  return (
    <LastReceived newestMs={rowTimes.length === 0 ? null : Math.max(...rowTimes)} nowMs={nowMs} />
  );
}

/** The settings a harness has off, and the edits that turn them on. */
function SetupPlan({ harness }: { harness: HarnessStatusOutput }) {
  const offKeys = harness.settings.filter((setting) => !setting.is_on).map(({ key }) => key);
  return (
    // Zero wide to the table's sizing, then as wide as the row, so a long line scrolls in its block.
    <div className="flex w-0 min-w-full flex-col gap-2 py-2">
      <p>
        Off: <span className="font-mono text-xs">{offKeys.join(", ")}</span>
      </p>
      {harness.plan.map((edit) => (
        <div key={edit.file} className="flex flex-col gap-1">
          <p>
            Add to <span className="font-mono text-xs">{edit.file}</span>:
          </p>
          <CodeBlock code={edit.text} />
        </div>
      ))}
    </div>
  );
}

/** Whether a harness is installed with a recommended setting off. */
function needsSetup(harness: HarnessStatusOutput): boolean {
  return harness.install.kind !== "absent" && harness.settings.some((setting) => !setting.is_on);
}

/**
 * Whether a harness is installed and every recommended setting is on; one that needs setup is a
 * button that folds its plan out under its row. One with no setting scry can check is only
 * installed, since scry can't tell whether it is set up.
 */
function SetupStatus({
  harness,
  isOpen,
  onToggle,
}: {
  harness: HarnessStatusOutput;
  isOpen: boolean;
  onToggle: () => void;
}) {
  if (harness.install.kind === "absent") {
    return <span className="text-muted-foreground">Not installed</span>;
  }
  if (harness.settings.length === 0) return <span>Installed</span>;
  if (!needsSetup(harness)) return <Status level="healthy" label="Set up" />;
  return (
    <button
      type="button"
      aria-expanded={isOpen}
      onClick={onToggle}
      className="inline-flex items-center gap-1"
    >
      <Status level="warning" label="Needs setup" />
      <ChevronRightIcon
        aria-hidden="true"
        className={cn(
          "size-3.5 shrink-0 text-muted-foreground transition-transform",
          isOpen && "rotate-90",
        )}
      />
    </button>
  );
}

/** A harness's row, and while open the row under it with what its setup needs. */
function HarnessRows({
  harness,
  lag,
  nowMs,
}: {
  harness: HarnessStatusOutput;
  lag: PipelineLagOutput | null;
  nowMs: number;
}) {
  const [isOpen, setIsOpen] = useState(false);
  const streams = harness.streams.map(({ stream }) => stream);
  return (
    <>
      {/* A harness that needs setup is an action, so its row takes its warning's tint. */}
      <TableRow {...(needsSetup(harness) ? { level: "warning" as const } : {})}>
        <TableCell>
          {isHarness(harness.harness) ? (
            <HarnessBadge harness={harness.harness} />
          ) : (
            harness.harness
          )}
        </TableCell>
        <TableCell className="whitespace-normal max-sm:hidden">
          <StreamNames streams={streams} />
        </TableCell>
        <TableCell>
          <VersionCell install={harness.install} />
        </TableCell>
        <TableCell className="max-sm:hidden">
          <HarnessLastReceived streams={streams} lag={lag} nowMs={nowMs} />
        </TableCell>
        <TableCell className="text-right">
          <SetupStatus
            harness={harness}
            isOpen={isOpen}
            onToggle={() => {
              setIsOpen((previous) => !previous);
            }}
          />
        </TableCell>
      </TableRow>
      {/* A refetch can find every setting on while the plan is open, which leaves nothing to show. */}
      {isOpen && needsSetup(harness) && (
        <TableRow>
          <TableCell colSpan={5} className="whitespace-normal">
            <SetupPlan harness={harness} />
          </TableCell>
        </TableRow>
      )}
    </>
  );
}

/**
 * The Harnesses settings section: each harness scry reads, the streams it sends, its version,
 * its newest record and whether its telemetry is set up, with the edits that would set it up. It
 * only shows the plan; it changes no harness's configuration.
 */
export function HarnessesSettings() {
  const harnessesQuery = useHarnesses();
  const lagQuery = useLag();
  switch (harnessesQuery.status) {
    case "pending":
      return <Skeleton className="mx-5 mt-3 mb-4 h-16" />;
    case "error": {
      const failure = failedPanel(harnessesQuery);
      return (
        <PanelError
          message={`Couldn't load the harnesses: ${failure.message}`}
          // The table isn't shown under its error, so no data is left on screen.
          lastGoodTime={null}
          onRetry={failure.onRetry}
        />
      );
    }
    case "success": {
      const lag = lagQuery.data?.data ?? null;
      const lagFailure = lagQuery.status === "error" ? failedPanel(lagQuery) : null;
      const unreadTables = lag?.freshness_errors.map(({ table }) => table) ?? [];
      // What a failed or partial lag read means for the Last received column, after its label.
      let lagCaveat: ReactNode = null;
      if (lagFailure !== null) {
        lagCaveat = (
          <RefreshWarning
            failure={{
              ...lagFailure,
              message: `Couldn't read the newest records: ${lagFailure.message}`,
            }}
            {...(lagFailure.lastGoodTime === null ? { means: "Last received shows a dash." } : {})}
          />
        );
      } else if (unreadTables.length > 0) {
        lagCaveat = (
          <WarningTip
            message={`Couldn't read ${unreadTables.join(", ")}, so last received times may be older than they are.`}
          />
        );
      }
      return (
        <>
          <Table>
            <TableHeader>
              <TableRow>
                <TableHead>Harness</TableHead>
                <TableHead className="max-sm:hidden" isFill>
                  Sources
                </TableHead>
                <TableHead>Version</TableHead>
                <TableHead
                  className="max-sm:hidden"
                  {...(lagCaveat === null ? {} : { info: lagCaveat })}
                >
                  Last received
                </TableHead>
                {/* The status ends on the section's right edge, as a row's last control does. */}
                <TableHead className="text-right">Status</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {harnessesQuery.data.data.harnesses.map((harness) => (
                <HarnessRows
                  key={harness.harness}
                  harness={harness}
                  lag={lag}
                  nowMs={lagQuery.dataUpdatedAt}
                />
              ))}
            </TableBody>
          </Table>
        </>
      );
    }
    default: {
      const unknown: never = harnessesQuery;
      throw new Error(`cannot render harnesses query ${JSON.stringify(unknown)}`);
    }
  }
}
