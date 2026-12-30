import { useListAlerts } from "@scry/api/endpoints/monitors/monitors";
import type {
  ListAlertsQueryError,
  ListAlertsQueryResult,
} from "@scry/api/endpoints/monitors/monitors";
import type { AlertListOutput } from "@scry/api/model";
import type { UseQueryResult } from "@tanstack/react-query";

type Alert = AlertListOutput["alerts"][number];

/** A firing alert about lost records or a resource running out. */
export interface HealthAlert extends Alert {
  readonly category: "data_loss" | "resource";
  readonly state: Extract<Alert["state"], { kind: "firing" }>;
}

function isHealthAlert(alert: Alert): alert is HealthAlert {
  return (
    alert.state.kind === "firing" &&
    (alert.category === "data_loss" || alert.category === "resource")
  );
}

/**
 * The alerts on scry's own health that fire, and the read behind them. The server's monitors watch
 * in the background, so every page can read this.
 */
export function useHealthAlerts(): {
  alerts: HealthAlert[];
  query: UseQueryResult<ListAlertsQueryResult, ListAlertsQueryError>;
} {
  // Monitors run every minute by default, so a slower poll would show a change late.
  const query = useListAlerts({ query: { refetchInterval: 60_000 } });
  return { alerts: (query.data?.data.alerts ?? []).filter(isHealthAlert), query };
}
