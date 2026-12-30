import type { Feature } from "#/lib/slots";
import { FiringCount } from "./-components/firing-count";

/** The monitors feature's slot registrations: its tab counts the alerts that need a person. */
export const feature: Feature = {
  id: "monitors",
  nav: [{ label: "Monitors", to: "/monitors", count: FiringCount }],
};
