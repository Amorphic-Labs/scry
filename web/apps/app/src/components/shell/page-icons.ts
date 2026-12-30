import type { ComponentType } from "react";
import BellIcon from "lucide-react/icons/bell";
import CoinsIcon from "lucide-react/icons/coins";
import GaugeIcon from "lucide-react/icons/gauge";
import HeartPulseIcon from "lucide-react/icons/heart-pulse";
import HouseIcon from "lucide-react/icons/house";
import SettingsIcon from "lucide-react/icons/settings";
import SquareTerminalIcon from "lucide-react/icons/square-terminal";
import WaypointsIcon from "lucide-react/icons/waypoints";
import WrenchIcon from "lucide-react/icons/wrench";
import type { Destination } from "#/lib/shortcuts";

/** Each page's icon, by its path, in the rail and the command palette. */
export const PAGE_ICONS: Partial<Record<Destination["to"], ComponentType<{ className?: string }>>> =
  {
    "/": HouseIcon,
    "/settings": SettingsIcon,
    "/settings/pipeline": HeartPulseIcon,
    "/sessions": WaypointsIcon,
    "/usage": CoinsIcon,
    "/tools": WrenchIcon,
    "/latency": GaugeIcon,
    "/monitors": BellIcon,
    "/query": SquareTerminalIcon,
  };
