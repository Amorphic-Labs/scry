import { cn } from "cn";
import CircleCheckIcon from "lucide-react/icons/circle-check";
import CircleQuestionMarkIcon from "lucide-react/icons/circle-question-mark";
import CircleXIcon from "lucide-react/icons/circle-x";
import GaugeIcon from "lucide-react/icons/gauge";
import TriangleAlertIcon from "lucide-react/icons/triangle-alert";
import type { LucideIcon } from "lucide-react";
import { TruncatedText } from "./truncated-text";

/** How much a status asks for attention; `slow` is a warning that wears the slow tag's gauge. */
export type StatusLevel = "healthy" | "unknown" | "slow" | "warning" | "critical";

// Healthy stays quiet, its label fg-1 and icon fg-2; a warning colors its icon only, a critical
// its icon and label.
const LEVELS = {
  healthy: {
    Icon: CircleCheckIcon,
    className: "text-muted-foreground [&>svg]:text-muted-foreground",
  },
  unknown: { Icon: CircleQuestionMarkIcon, className: "text-muted-foreground" },
  slow: { Icon: GaugeIcon, className: "text-muted-foreground [&>svg]:text-warning" },
  warning: { Icon: TriangleAlertIcon, className: "text-muted-foreground [&>svg]:text-warning" },
  critical: { Icon: CircleXIcon, className: "text-critical" },
} as const satisfies Record<StatusLevel, { Icon: LucideIcon; className: string }>;

interface StatusProps {
  /** Sets the icon and its color. */
  level: StatusLevel;
  /** What the state is, such as "Done" or "Failed": the label carries the meaning; color only adds to it. */
  label: string;
  /** An icon that names the state more closely than the level's, such as a waiting hourglass. */
  icon?: LucideIcon;
  /** `inherit` takes the surrounding text size; `xs` sets 12px, as a list's state column reads. */
  size?: "inherit" | "xs";
  className?: string;
  /** Classes for the label, such as one that leaves only the icon in sight on a phone. */
  labelClassName?: string;
}

/**
 * A state shown as an icon and its label. The label sits on the line's baseline and takes the
 * surrounding text size, so in a table row it lines up with the numbers beside it; in a cell
 * narrower than it, the label ends in an ellipsis and shows whole on hover.
 */
export function Status({
  level,
  label,
  icon,
  size = "inherit",
  className,
  labelClassName,
}: StatusProps) {
  const { Icon: LevelIcon, className: levelClassName } = LEVELS[level];
  const Icon = icon ?? LevelIcon;
  return (
    <span
      className={cn(
        "inline-flex max-w-full items-baseline gap-1.5 whitespace-nowrap",
        size === "xs" && "text-xs",
        levelClassName,
        className,
      )}
    >
      <Icon aria-hidden="true" className="size-3.5 shrink-0 self-center" />
      <TruncatedText {...(labelClassName === undefined ? {} : { className: labelClassName })}>
        {label}
      </TruncatedText>
    </span>
  );
}
