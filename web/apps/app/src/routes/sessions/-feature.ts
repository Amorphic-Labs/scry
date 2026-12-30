import type { Feature } from "#/lib/slots";
import { RunningCount } from "./-components/running-count";

/** The sessions feature's slot registrations: its tab counts the sessions running now. */
export const feature: Feature = {
  id: "sessions",
  nav: [{ label: "Sessions", to: "/sessions", count: RunningCount }],
};
