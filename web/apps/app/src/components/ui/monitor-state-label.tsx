import { cn } from "cn";
import BellOffIcon from "lucide-react/icons/bell-off";
import BellRingIcon from "lucide-react/icons/bell-ring";
import CircleCheckIcon from "lucide-react/icons/circle-check";
import CircleOffIcon from "lucide-react/icons/circle-off";
import CircleXIcon from "lucide-react/icons/circle-x";
import HourglassIcon from "lucide-react/icons/hourglass";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import { monitorStatus } from "#/lib/monitor-rows";
import type { MonitorState } from "#/lib/monitor-rows";

// Each state's icon, and the colors of its label and icon: only a firing monitor, a failed run and
// a pending or waiting icon take color.
const LOOKS = {
  firing: { Icon: BellRingIcon, label: "", icon: "" },
  pending: { Icon: TriangleAlertIcon, label: "", icon: "text-warning" },
  failed: { Icon: CircleXIcon, label: "text-critical", icon: "text-critical" },
  snoozed: { Icon: BellOffIcon, label: "", icon: "text-muted-foreground" },
  waiting: { Icon: HourglassIcon, label: "", icon: "text-warning" },
  off: { Icon: CircleOffIcon, label: "", icon: "text-muted-foreground" },
  ok: { Icon: CircleCheckIcon, label: "", icon: "text-muted-foreground" },
} as const satisfies Record<
  MonitorState["kind"],
  { Icon: typeof BellRingIcon; label: string; icon: string }
>;

interface MonitorStateLabelProps {
  state: MonitorState;
  className?: string;
}

/** Where a monitor stands, as an icon and a 12px label in its state's color. */
export function MonitorStateLabel({ state, className }: MonitorStateLabelProps) {
  const { label } = monitorStatus(state);
  const { Icon, ...look } = LOOKS[state.kind];
  // A firing monitor wears its severity: a critical one in red, a warning one with an amber bell.
  const isCritical = state.kind === "firing" && state.severity === "critical";
  const isWarning = state.kind === "firing" && state.severity === "warning";
  return (
    <span
      className={cn(
        "inline-flex min-w-0 items-center gap-1.5 text-xs whitespace-nowrap text-fg-1",
        look.label,
        isCritical && "text-critical",
        className,
      )}
    >
      <Icon
        aria-hidden="true"
        className={cn("size-3.5 shrink-0", look.icon, isWarning && "text-warning")}
      />
      <span className="truncate">{label}</span>
    </span>
  );
}
