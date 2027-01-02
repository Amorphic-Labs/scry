import type { NotificationSettingsOutput, NotificationFormat } from "@scry/api/model";

export const SERVICES = {
  ntfy: "ntfy",
  slack: "Slack",
  discord: "Discord",
  json: "JSON",
} as const satisfies Record<NotificationFormat, string>;

/** The optional name distinguishes destinations on the same service. */
export function destinationName(saved: NotificationSettingsOutput): string {
  return saved.name || SERVICES[saved.format];
}
