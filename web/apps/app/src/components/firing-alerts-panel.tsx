import type { InboxItemOutput } from "@scry/api/model";
import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import { useState } from "react";
import { TruncatedText } from "#/components/ui/truncated-text";
import { Panel } from "#/components/ui/panel";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";

import { Status } from "#/components/ui/status";
import { formatDuration } from "#/components/charts/format";
import { queryPanelState } from "#/lib/query-panel-state";
import { distinctAccountNames } from "#/lib/group-label";
import type { AccountDisplayNames } from "#/lib/group-label";
import {
  actionableSeverity,
  alertGroup,
  coarseAge,
  hasAccountAlert,
  itemDetail,
  sessionLabel,
} from "#/lib/inbox";
import { INBOX_POLL_MS, defaultWindowInboxOptions } from "#/lib/inbox-queries";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { InboxItemSheet } from "#/components/inbox-item-sheet";
import { SEVERITY_LABELS } from "#/lib/monitor-rows";
import { HeadedSkeleton } from "#/components/headed-skeleton";

/** An inbox item that is a firing alert. */
interface FiringItem extends InboxItemOutput {
  readonly severity: "warning" | "critical";
}

/** The firing alerts no one has acknowledged or muted, critical first, then the oldest. */
function firingItems(items: readonly InboxItemOutput[]): FiringItem[] {
  return items
    .flatMap((item) => {
      const severity = actionableSeverity(item);
      return severity === null ? [] : [{ ...item, severity }];
    })
    .toSorted(
      (a, b) =>
        Number(b.severity === "critical") - Number(a.severity === "critical") ||
        Date.parse(a.opened_at) - Date.parse(b.opened_at) ||
        a.id.localeCompare(b.id),
    );
}

/** The session labels two or more firing sessions share, so their rows name them by id. */
function sharedSessionLabels(firing: readonly FiringItem[]): ReadonlySet<string> {
  const idsByLabel = new Map<string, Set<string>>();
  for (const item of firing) {
    if (item.session === null) continue;
    const label = sessionLabel(item);
    idsByLabel.set(label, (idsByLabel.get(label) ?? new Set<string>()).add(item.session.id));
  }
  return new Set([...idsByLabel].filter(([, ids]) => ids.size > 1).map(([label]) => label));
}

/**
 * A firing alert's group as its row names it: the group without its session (`itemDetail`), then
 * the session by its label, or by its id where `sharedLabels` holds that label.
 */
function groupLabel(
  item: FiringItem,
  sharedLabels: ReadonlySet<string>,
  accountNames: AccountDisplayNames,
): string {
  const detail = itemDetail(item, { accountNames });
  if (item.session === null) return detail;
  const label = sessionLabel(item);
  const session = sharedLabels.has(label) ? item.session.id : label;
  return [detail, `session ${session}`].filter((part) => part !== "").join(", ");
}

/** The panel's sub line: how many alerts fire. */
function firingSub(count: number): string {
  if (count === 0) return "No alerts firing";
  return count === 1 ? "1 alert firing" : `${count} alerts firing`;
}

interface FiringAlertsPanelProps {
  title: string;
  /**
   * How many alerts it lists before "All in Monitors" hands over, as the header bell does;
   * null lists every one, as Monitors' Firing does.
   */
  rowLimit: number | null;
}

/**
 * The firing alerts no one has acknowledged or muted, one row per alert's group, each opening its
 * item's sheet to acknowledge or mute.
 */
export function FiringAlertsPanel({ title, rowLimit }: FiringAlertsPanelProps) {
  const inbox = useQuery({ ...defaultWindowInboxOptions(), refetchInterval: INBOX_POLL_MS });
  const [selectedId, setSelectedId] = useState<string | null>(null);
  const items = inbox.data?.data.items ?? null;
  const firing = items === null ? null : firingItems(items);
  const visibleFiring = firing === null ? [] : firing.slice(0, rowLimit ?? undefined);
  const sharedLabels = sharedSessionLabels(firing ?? []);
  const nowMs = inbox.dataUpdatedAt;
  const selected = items?.find((item) => item.id === selectedId) ?? null;
  const hints = useQuotaAccountNames({
    isEnabled:
      visibleFiring.some(hasAccountAlert) || (selected !== null && hasAccountAlert(selected)),
  });
  const accountNames = distinctAccountNames((firing ?? []).map(alertGroup), hints);
  return (
    <>
      <Panel
        title={title}
        {...(firing === null
          ? {}
          : {
              sub: firingSub(firing.length),
            })}
        {...(firing !== null &&
        rowLimit !== null &&
        (firing.length === 0 || firing.length > rowLimit)
          ? {
              actions: (
                <Link
                  to="/monitors"
                  className="text-xs text-muted-foreground hover:text-foreground"
                >
                  All in Monitors
                </Link>
              ),
            }
          : {})}
        // Nothing firing reads in the sub line, so a quiet page spends one row on it: no empty
        // message, so the body stays empty and the title row closes on the grid's seam.
        state={queryPanelState(inbox, null)}
        emptySize="compact"
        skeleton={<HeadedSkeleton rows={1} />}
        body="flush"
      >
        {firing !== null && firing.length > 0 && (
          <Table fold="last">
            <TableHeader>
              <TableRow>
                <TableHead isFill>Alert</TableHead>
                <TableHead>Severity</TableHead>
                <TableHead variant="numeric">Firing for</TableHead>
              </TableRow>
            </TableHeader>
            <TableBody>
              {visibleFiring.map((item) => {
                const group = groupLabel(item, sharedLabels, accountNames);
                return (
                  // A firing alert needs action, so its row wears its severity's tint
                  // (web/DESIGN.md "Colour"); the open sheet's row is marked selected.
                  <TableRow
                    key={item.id}
                    className="relative"
                    level={item.severity}
                    isSelected={item.id === selectedId}
                  >
                    <TableCell>
                      <span className="flex min-w-0 flex-col gap-0.5 py-1.5 @2xl/table:flex-row @2xl/table:items-baseline @2xl/table:gap-1.5 @2xl/table:py-0">
                        <TruncatedText
                          // Named with its group too, which tells apart one monitor's alerts.
                          render={
                            <button
                              type="button"
                              aria-label={group === "" ? item.title : `${item.title}, ${group}`}
                              onClick={() => setSelectedId(item.id)}
                            />
                          }
                          variant="row-link"
                          className="text-left"
                        >
                          {item.title}
                        </TruncatedText>
                        {group !== "" && (
                          <TruncatedText className="text-muted-foreground @max-2xl/table:wrap-anywhere @max-2xl/table:whitespace-normal">
                            {group}
                          </TruncatedText>
                        )}
                      </span>
                    </TableCell>
                    <TableCell>
                      <Status
                        level={item.severity}
                        label={SEVERITY_LABELS[item.severity]}
                        size="xs"
                      />
                    </TableCell>
                    <TableCell variant="numeric" tone="muted">
                      {/* Raised over the row's button, so its exact age shows on hover. */}
                      <TruncatedText
                        className="relative z-1"
                        tip={formatDuration(Math.max(0, nowMs - Date.parse(item.opened_at)))}
                      >
                        {coarseAge(Math.max(0, nowMs - Date.parse(item.opened_at)))}
                      </TruncatedText>
                    </TableCell>
                  </TableRow>
                );
              })}
            </TableBody>
          </Table>
        )}
      </Panel>
      {selected !== null && (
        <InboxItemSheet
          key={selected.id}
          item={selected}
          accountNames={accountNames}
          nowMs={nowMs}
          // Over the page's content beside the panel, which isn't the list it details.
          modal="trap-focus"
          onClose={() => setSelectedId(null)}
        />
      )}
    </>
  );
}
