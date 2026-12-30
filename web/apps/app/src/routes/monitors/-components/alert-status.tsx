import type { AlertOutput } from "@scry/api/model";
import { Status } from "#/components/ui/status";

/** An alert's state, or an explicit gap when current alerts do not prove a retained key's state. */
export function AlertStatus({ alert }: { alert: AlertOutput | undefined }) {
  if (alert === undefined) return <span className="text-muted-foreground">State not returned</span>;
  const { state } = alert;
  switch (state.kind) {
    case "firing":
      return <Status level={state.severity} label="Firing" />;
    case "pending":
      return <Status level="warning" label="Pending" />;
    case "resolved":
      return <Status level="healthy" label="Resolved" />;
    case "ok":
      return <Status level="healthy" label="OK" />;
    case "waiting":
      return <Status level="healthy" label="Waiting" />;
    case "disabled":
      return <Status level="healthy" label="Off" />;
    case "snoozed":
      return <Status level="healthy" label="Snoozed" />;
    default: {
      const unknown: never = state;
      throw new Error(`cannot show alert state ${JSON.stringify(unknown)}`);
    }
  }
}

/** The tint of a row whose alert needs a look: a firing one's severity, or amber while pending. */
export function alertTint(alert: AlertOutput | undefined) {
  if (alert?.state.kind === "firing") return { level: alert.state.severity };
  return alert?.state.kind === "pending" ? ({ level: "warning" } as const) : {};
}
