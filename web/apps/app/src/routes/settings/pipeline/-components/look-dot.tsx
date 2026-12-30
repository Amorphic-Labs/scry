import { CardTitle } from "#/components/ui/hover-card";
import { Tooltip, TooltipContent, TooltipTrigger } from "#/components/ui/tooltip";
import { useHealthAlerts } from "./health-alerts";

/**
 * A warning dot while an alert on scry's own health fires, naming its monitors, which System
 * health's Needs a look lists; else nothing.
 */
export function LookDot() {
  const { alerts } = useHealthAlerts();
  if (alerts.length === 0) return null;
  const names = [...new Set(alerts.map(({ name }) => name))].join(", ");
  return (
    <Tooltip>
      <TooltipTrigger render={<span className="inline-flex size-1.5 rounded-full bg-warning" />}>
        <span className="sr-only">Needs a look: {names}</span>
      </TooltipTrigger>
      <TooltipContent>
        <CardTitle>Needs a look</CardTitle>
        {names}
      </TooltipContent>
    </Tooltip>
  );
}
