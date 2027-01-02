import BellIcon from "lucide-react/icons/bell";
import type { Feature } from "#/lib/slots";
import { FiringCount } from "./-components/firing-count";
import { NotificationsSettings } from "./-components/notifications-settings";

/**
 * The monitors feature's slot registrations: its tab counts the alerts that need a person, and its
 * settings section says where to send them.
 */
export const feature: Feature = {
  id: "monitors",
  nav: [{ label: "Monitors", to: "/monitors", count: FiringCount }],
  settingsSections: [{ title: "Notifications", icon: BellIcon, component: NotificationsSettings }],
};
