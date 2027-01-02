import { Badge } from "#/components/ui/badge";
import { useActionableAlerts } from "./actionable-alerts";

/** How many waits and firing alerts need attention, as the Monitors tab's count. */
export function FiringCount() {
  const alerts = useActionableAlerts();
  const hasWait = alerts.data?.some((item) => item.detail.kind === "wait") ?? false;
  const count = alerts.data?.length ?? 0;
  const action = count === 1 ? " needs action" : " need action";
  return (
    count > 0 && (
      <Badge>
        {count}
        <span className="sr-only">{hasWait ? action : " firing"}</span>
      </Badge>
    )
  );
}
