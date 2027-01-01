import { useUncounted } from "@scry/api/endpoints/pipeline-health/pipeline-health";
import { useState } from "react";
import { Button } from "#/components/ui/button";
import type { UncountedListOutput, UncountedParams } from "@scry/api/model";
import { formatDateTime } from "#/components/charts/format";
import { Section } from "#/components/ui/section";
import { Sheet, SheetContent, SheetDescription, SheetTitle } from "#/components/ui/sheet";
import { TruncatedPath } from "#/components/ui/truncated-path";
import { harnessName } from "#/lib/harness";
import { useMetricTimeZone, browserTimeZone } from "#/lib/time-zone";
import { UNCOUNTED_REASON_NAMES, UNREAD_PATH_REASON_NAMES } from "#/lib/uncounted";

interface UncountedSheetProps {
  list: UncountedListOutput;
  params: UncountedParams;
  onClose: () => void;
}

/**
 * What the totals leave out: each line scry can't count, newest first, with its file, its number
 * in it and why, then the files and folders it can't read.
 */
export function UncountedSheet({ list: first, params, onClose }: UncountedSheetProps) {
  const [pages, setPages] = useState<string[]>([]);
  const token = pages.at(-1);
  const older = useUncounted(
    { ...params, page_token: token },
    { query: { enabled: token !== undefined } },
  );
  const list = token === undefined ? first : older.data?.data;
  const next = list?.next_page_token;
  const timeZone = useMetricTimeZone() ?? browserTimeZone();
  const count = first.record_count.toLocaleString("en-US");
  return (
    <Sheet
      open
      onOpenChange={(isOpen) => {
        if (!isOpen) onClose();
      }}
    >
      <SheetContent className="sm:data-[side=right]:w-150">
        <div className="flex shrink-0 flex-col gap-0.5 py-2.5 pr-11 pl-5">
          <SheetTitle>Not counted</SheetTitle>
          <SheetDescription>
            Check the original lines for damage and make sure scry can read the files and folders
            below.
          </SheetDescription>
        </div>
        {first.records.length > 0 && (
          <Section
            title="Lines"
            aside={
              token === undefined && first.record_count > first.records.length
                ? `newest ${first.records.length.toLocaleString("en-US")} of ${count}`
                : count
            }
            actions={
              <>
                {token !== undefined && (
                  <Button variant="ghost" size="sm" onClick={() => setPages(pages.slice(0, -1))}>
                    Newer
                  </Button>
                )}
                {next != null && (
                  <Button variant="ghost" size="sm" onClick={() => setPages([...pages, next])}>
                    Older
                  </Button>
                )}
              </>
            }
            body="flush"
          >
            {list === undefined && (
              <output className="block px-5 py-2 text-xs text-muted-foreground">
                {older.isError
                  ? "Couldn’t load these lines. Select Newer and try again."
                  : "Loading…"}
              </output>
            )}
            <ul>
              {list?.records.map((record) => (
                <UncountedRow
                  key={record.id}
                  // A record of no file, such as a telemetry event, names its session instead.
                  place={record.file ?? `session ${record.session_id ?? "unknown"}`}
                  details={[
                    ...(record.line === null ? [] : [`Line ${String(record.line)}`]),
                    ...(record.line === null && record.offset !== null
                      ? [`Byte ${String(record.offset)}`]
                      : []),
                    record.reason === "unknown_kind"
                      ? `${UNCOUNTED_REASON_NAMES.unknown_kind} (${record.record_kind ?? "no kind"})`
                      : UNCOUNTED_REASON_NAMES[record.reason],
                    harnessName(record.harness),
                    formatDateTime(Date.parse(record.at), timeZone),
                  ]}
                />
              ))}
            </ul>
          </Section>
        )}
        {first.paths.length > 0 && (
          <Section
            title="Files and folders"
            aside={first.paths.length.toLocaleString("en-US")}
            body="flush"
          >
            <ul>
              {first.paths.map((path) => (
                <UncountedRow
                  key={path.path}
                  place={path.path}
                  details={[UNREAD_PATH_REASON_NAMES[path.reason], harnessName(path.harness)]}
                />
              ))}
            </ul>
          </Section>
        )}
      </SheetContent>
    </Sheet>
  );
}

/** One thing not counted: where it is, over why and what it is. */
function UncountedRow({ place, details }: { place: string; details: readonly string[] }) {
  return (
    <li className="flex min-w-0 flex-col gap-0.5 border-t border-line px-5 py-2 text-xs first:border-t-0">
      <TruncatedPath path={place} />
      <span className="text-muted-foreground">{details.join(" · ")}</span>
    </li>
  );
}
