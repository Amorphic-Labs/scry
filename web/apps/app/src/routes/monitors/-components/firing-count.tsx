import { Badge } from "#/components/ui/badge";
import { useActionableAlerts } from "./actionable-alerts";

/** How many alerts fire with no one acknowledging or muting them, as the Monitors tab's count. */
export function FiringCount() {
  const alerts = useActionableAlerts();
  const count = alerts.data?.length ?? 0;
  return (
    count > 0 && (
      <Badge>
        {count}
        <span className="sr-only"> firing</span>
      </Badge>
    )
  );
}
