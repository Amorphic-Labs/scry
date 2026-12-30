import type { AlertOutput } from "@scry/api/model";
import { NO_VALUE } from "#/components/charts/format";
import { ShowAllRow, useRowLimit } from "#/components/ui/sortable-table";
import {
  Table,
  TableBody,
  TableCell,
  TableHead,
  TableHeader,
  TableRow,
} from "#/components/ui/table";
import { TruncatedText } from "#/components/ui/truncated-text";
import { hasAccountGroup } from "#/lib/group-label";
import { useQuotaAccountNames } from "#/lib/quota-account-names";
import { AlertLink } from "./alert-link";
import { AlertStatus, alertTint } from "./alert-status";
import { groupLabel, rawGroupLabel } from "./overview-data";
import { Moment } from "./moment";
import { valueText } from "./monitor-value";

interface FiringsTableProps {
  alerts: readonly AlertOutput[];
  hasItemLinks?: boolean;
  /** What the table says when it has no episode. */
  emptyMessage?: string;
}

/**
 * The alert episodes the state endpoint returns, not a complete historical firing ledger, each with
 * its inbox item's link unless `hasItemLinks` is false, as for a backtest's episodes, which have
 * none.
 */
export function FiringsTable({
  alerts,
  hasItemLinks = true,
  emptyMessage = "The alerts endpoint returned no firing, pending or resolved episode.",
}: FiringsTableProps) {
  const episodes = alerts.filter((alert) => "alert_id" in alert.state);
  const { visible, showAllState } = useRowLimit(episodes);
  const hasAccount = visible.some(
    ({ state }) =>
      "target" in state && state.target.kind === "group" && hasAccountGroup(state.target.group),
  );
  const accountNames = useQuotaAccountNames({ isEnabled: hasAccount });
  if (episodes.length === 0)
    return <p className="px-5 py-3 text-sm text-muted-foreground">{emptyMessage}</p>;
  return (
    <Table variant="ruled">
      <TableHeader>
        <TableRow>
          {/* Every column is as wide as its content; the first fills the rest. */}
          <TableHead>Group</TableHead>
          <TableHead>State</TableHead>
          <TableHead className="hidden sm:table-cell">Started</TableHead>
          <TableHead className="hidden md:table-cell">Ended</TableHead>
          <TableHead variant="numeric" className="hidden lg:table-cell">
            Value
          </TableHead>
          {hasItemLinks && <TableHead className="text-right">Item</TableHead>}
        </TableRow>
      </TableHeader>
      <TableBody>
        {visible.map((alert) => {
          const { state } = alert;
          if (!("alert_id" in state)) return null;
          const group =
            state.target.kind === "no_data"
              ? "No data"
              : groupLabel(state.target.group, { accountNames });
          const rawGroup =
            state.target.kind === "no_data" ? "No data" : rawGroupLabel(state.target.group);
          return (
            <TableRow key={state.alert_id} {...alertTint(alert)}>
              <TableCell>
                <TruncatedText
                  className="max-w-80"
                  {...(rawGroup !== group ? { tip: rawGroup } : {})}
                >
                  {group}
                </TruncatedText>
              </TableCell>
              <TableCell>
                <AlertStatus alert={alert} />
              </TableCell>
              <TableCell className="hidden sm:table-cell">
                <Moment value={state.kind === "pending" ? state.pending_since : state.fired_at} />
              </TableCell>
              <TableCell className="hidden md:table-cell">
                {state.kind === "resolved" ? <Moment value={state.resolved_at} /> : NO_VALUE}
              </TableCell>
              <TableCell variant="numeric" className="hidden lg:table-cell">
                {valueText(state.value, state.unit)}
              </TableCell>
              {hasItemLinks && (
                <TableCell className="text-right">
                  <AlertLink alert={alert} />
                </TableCell>
              )}
            </TableRow>
          );
        })}
        {showAllState !== null && (
          <ShowAllRow {...showAllState} columnCount={hasItemLinks ? 6 : 5} noun="episodes" />
        )}
      </TableBody>
    </Table>
  );
}
