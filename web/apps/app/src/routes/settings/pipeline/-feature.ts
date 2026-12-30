import HeartPulseIcon from "lucide-react/icons/heart-pulse";
import PlugIcon from "lucide-react/icons/plug";
import type { Feature } from "#/lib/slots";
import { HarnessesSettings } from "./-components/harnesses-settings";
import { LookDot } from "./-components/look-dot";

/** The pipeline feature's slot registrations: its page is System health, under Settings. */
export const feature: Feature = {
  id: "pipeline",
  settingsSections: [{ title: "Harnesses", icon: PlugIcon, component: HarnessesSettings }],
  settingsPages: [
    { label: "System health", icon: HeartPulseIcon, to: "/settings/pipeline", alert: LookDot },
  ],
};
