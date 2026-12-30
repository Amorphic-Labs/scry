import { Status } from "#/components/ui/status";
import { LiveDot } from "#/components/live-dot";
import type { SessionState } from "./session-list";

interface SessionStatusProps {
  readonly state: SessionState;
  /** Classes for the label, such as one that leaves only the mark in sight on a phone. */
  readonly labelClassName?: string;
}

/**
 * A session's state as a list, header or tree shows it: every mark in the same 14px box and 6px
 * gap as Status draws its icon, so labels start at one x on every row.
 */
export function SessionStatus({ state, labelClassName }: SessionStatusProps) {
  return state.level === "running" ? (
    <span className="inline-flex items-center gap-1.5 whitespace-nowrap text-muted-foreground">
      <LiveDot />
      <span className={labelClassName}>{state.label}</span>
    </span>
  ) : (
    <Status
      level={state.level}
      label={state.label}
      {...(labelClassName === undefined ? {} : { labelClassName })}
    />
  );
}
