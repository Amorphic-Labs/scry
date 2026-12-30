import { useCurrentQuota } from "./quota-queries";
import type { QuotaQuery } from "./quota-queries";
import type { RouteHintOutput } from "@scry/api/model";
import { Panel } from "#/components/ui/panel";
import type { PanelState } from "#/components/ui/panel";
import { SkeletonRows } from "#/components/ui/skeleton";
import { queryPanelState } from "#/lib/query-panel-state";
import { countOf } from "#/components/charts/format";
import { QuotaRows } from "./quota-rows";
import { loginMeters } from "./quota-data";
import type { LoginMeters } from "./quota-data";

interface QuotaNowProps {
  isEnabled: boolean;
}

/**
 * Every quota window of every login now, one row each with what happens next and where its share
 * lands at the reset.
 */
export function QuotaNow({ isEnabled }: QuotaNowProps) {
  const routeHint = useCurrentQuota({ isEnabled });
  const hint = routeHint.data?.data;
  return (
    <Panel
      title="Quota"
      sub={hint === undefined ? "now" : quotaSub(loginMeters(hint, routeHint.dataUpdatedAt))}
      state={quotaPanelState(routeHint, hint)}
      emptySize="compact"
      skeleton={
        <div aria-hidden="true">
          <div className="h-8" />
          <SkeletonRows rows={4} />
        </div>
      }
      body="flush"
    >
      {hint !== undefined && <QuotaRows hint={hint} nowMs={routeHint.dataUpdatedAt} />}
    </Panel>
  );
}

/** The panel's sub line: how many logins and windows the rows list, such as "now, 2 logins, 5 windows". */
function quotaSub(logins: readonly LoginMeters[]): string {
  const windowCount = logins.reduce((count, login) => count + login.windows.length, 0);
  return `now, ${countOf(logins.length, "login")}, ${countOf(windowCount, "window")}`;
}

/** The quota panels' state: loading, failed, or empty when no login has a reading. */
export function quotaPanelState(
  routeHint: QuotaQuery,
  hint: RouteHintOutput | undefined,
): PanelState {
  return queryPanelState(
    routeHint,
    hint !== undefined && hint.options.length === 0
      ? `No quota readings in the last ${hint.readings_days} days`
      : null,
  );
}
