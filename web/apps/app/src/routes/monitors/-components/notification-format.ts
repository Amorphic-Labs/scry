import type { NotificationFormat } from "@scry/api/model";

/**
 * The format the service at `address` most likely reads: ntfy's for a host named for it, Slack's
 * for its webhooks and for Discord's address that takes them, and a JSON object for any other.
 */
export function guessedFormat(address: string): NotificationFormat {
  if (!URL.canParse(address)) return "ntfy";
  const { hostname, pathname } = new URL(address);
  if (
    /(?:^|\.)discord(?:app)?\.com$/u.test(hostname) &&
    pathname.includes("/api/webhooks/") &&
    !pathname.endsWith("/slack")
  )
    return "discord";
  if (hostname.includes("ntfy")) return "ntfy";
  return hostname === "hooks.slack.com" || pathname.endsWith("/slack") ? "slack" : "json";
}
