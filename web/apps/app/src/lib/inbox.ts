import type { InboxItemOutput, InboxSubjectOutput } from "@scry/api/model";
import BellOffIcon from "lucide-react/icons/bell-off";
import CheckIcon from "lucide-react/icons/check";
import CircleAlertIcon from "lucide-react/icons/circle-alert";
import CircleCheckIcon from "lucide-react/icons/circle-check";
import HourglassIcon from "lucide-react/icons/hourglass";
import type { LucideIcon } from "lucide-react";
import type { StatusLevel } from "#/components/ui/status";
import { folderName } from "./folder-name";
import {
  formatGroupLabel,
  formatRawGroupLabel,
  hasAccountGroup,
  NO_ACCOUNT_NAMES,
} from "./group-label";
import type { AccountDisplayNames, GroupDimension } from "./group-label";
import { harnessName } from "./harness";
import { givenName } from "./session-name";
import { MINUTE_MS } from "./time-range";

/**
 * The row tint of an open wait or firing alert that still asks for a person,
 * neither acknowledged nor muted, as counted in Monitors and listed under the notification bell. Otherwise null.
 */
export function actionableSeverity(item: InboxItemOutput): "warning" | "critical" | null {
  const { detail } = item;
  if (item.resolved_at !== null || item.acknowledged_at !== null || item.mute !== null) return null;
  if (detail.kind === "wait") return "warning";
  return detail.alert.state.kind === "firing" ? detail.alert.state.severity : null;
}

/** Whether a wait or firing alert still asks for a person (`actionableSeverity`). */
export function isActionableItem(item: InboxItemOutput): boolean {
  return actionableSeverity(item) !== null;
}

/** Where an item stands, as its row shows it. */
export function itemStatus(item: InboxItemOutput): {
  level: StatusLevel;
  label: string;
  icon: LucideIcon;
} {
  if (item.resolved_at !== null) {
    return { level: "healthy", label: "Resolved", icon: CircleCheckIcon };
  }
  if (item.mute !== null) return { level: "healthy", label: "Muted", icon: BellOffIcon };
  if (item.acknowledged_at !== null) {
    return { level: "healthy", label: "Acknowledged", icon: CheckIcon };
  }
  const { detail } = item;
  switch (detail.kind) {
    case "wait":
      return { level: "warning", label: "Waiting", icon: HourglassIcon };
    case "alert":
      return {
        level: item.is_urgent ? "critical" : "warning",
        label: "Firing",
        icon: CircleAlertIcon,
      };
    default: {
      const unknown: never = detail;
      throw new Error(`unhandled inbox detail ${JSON.stringify(unknown)}`);
    }
  }
}

/** The dimensions of a grouped alert, empty for waits and monitor-wide events. */
export function alertGroup(item: InboxItemOutput): readonly GroupDimension[] {
  const { detail } = item;
  if (detail.kind !== "alert") return [];
  const { state } = detail.alert;
  return "target" in state && state.target.kind === "group" ? state.target.group : [];
}

/** Whether `item` is an alert targeting a group with both `harness` and `account` dimensions. */
export function hasAccountAlert(item: InboxItemOutput): boolean {
  return hasAccountGroup(alertGroup(item));
}

/**
 * The note after an item's title: the wait's kind, or the alert's group without its session,
 * which the row's Session column names. Known harnesses read by product name and account groups
 * resolve through `accountNames` when both `harness` and `account` match, else a short fallback.
 */
export function itemDetail(
  item: InboxItemOutput,
  {
    accountNames = NO_ACCOUNT_NAMES,
    formatGroup = formatGroupLabel,
  }: {
    readonly accountNames?: AccountDisplayNames;
    readonly formatGroup?: typeof formatGroupLabel;
  } = {},
): string {
  const { detail } = item;
  switch (detail.kind) {
    case "wait": {
      if (detail.wait_kind === "hit_limit") return "";
      if (detail.wait_kind !== "permission") return detail.question ?? "";
      const what = "Permission prompt";
      return detail.mcp_server === null ? what : `${what} · MCP ${detail.mcp_server}`;
    }
    case "alert": {
      const { state } = detail.alert;
      switch (state.kind) {
        case "pending":
        case "firing":
        case "resolved":
          if (state.target.kind === "no_data") return "No data";
          return formatGroup(state.target.group, {
            accountNames,
            exclude: ["session_id"],
            separator: " ",
          });
        // A monitor-wide state is about no group.
        case "ok":
        case "waiting":
        case "snoozed":
        case "disabled":
          return detail.alert.name;
        default: {
          const unknown: never = state;
          throw new Error(`unhandled alert state ${JSON.stringify(unknown)}`);
        }
      }
    }
    default: {
      const unknown: never = detail;
      throw new Error(`unhandled inbox detail ${JSON.stringify(unknown)}`);
    }
  }
}

/**
 * The alert's raw `dimension value` group without its session, preserving full identifiers for
 * exact diagnostics; matches `itemDetail` for non-group states and waits.
 */
export function rawItemDetail(item: InboxItemOutput): string {
  return itemDetail(item, { formatGroup: formatRawGroupLabel });
}

/**
 * An elapsed time as a row's Since reads it, to its largest unit: `11 min`, `3 h`, `2 d`; a
 * minute at least, so an item that just opened doesn't read `0 min`.
 */
export function coarseAge(elapsedMs: number): string {
  const minutes = Math.round(elapsedMs / MINUTE_MS);
  if (minutes < 60) return `${Math.max(1, minutes)} min`;
  // Each unit is picked after rounding, so 23.6 hours reads `1 d`, not `24 h`.
  const hours = Math.round(minutes / 60);
  if (hours < 24) return `${hours} h`;
  return `${Math.round(minutes / 1440)} d`;
}

/** The session an item happened in, by its title, else its first prompt, else its folder and branch. */
export function sessionLabel(item: InboxItemOutput): string {
  const { session } = item;
  if (session === null) return "";
  const given = givenName(session);
  if (given !== null) return given;
  const folder = session.cwd === null ? "" : folderName(session.cwd);
  const place = [folder, session.git_branch ?? ""].filter((part) => part !== "").join(" ");
  return place === "" ? session.id : place;
}

/** How a subject reads to a person: its kind as a noun, and its own name. */
export interface SubjectLabel {
  /** The kind, lowercase but for an initialism: "session", "MCP server". */
  readonly noun: string;
  /**
   * A tool's name without its harness, a harness's product name, a skill's or an MCP server's
   * id; null for a subject an id alone names (a session, turn, call, monitor or hook).
   */
  readonly name: string | null;
}

/** `subject`'s kind and name as a person reads them. */
export function subjectLabel(subject: InboxSubjectOutput): SubjectLabel {
  switch (subject.kind) {
    case "session":
    case "turn":
    case "call":
    case "monitor":
    case "hook":
      return { noun: subject.kind, name: null };
    case "tool":
      // A tool's id is `<harness>/<name>`, and its name keeps its own case.
      return { noun: "tool", name: subject.id.slice(subject.id.indexOf("/") + 1) };
    case "mcp_server":
      return { noun: "MCP server", name: subject.id };
    case "skill":
      return { noun: "skill", name: subject.id };
    case "harness":
      return { noun: "harness", name: harnessName(subject.id) };
    default: {
      const unknown: never = subject.kind;
      throw new Error(`unhandled subject kind ${JSON.stringify(unknown)}`);
    }
  }
}

/** `phrase` with its first letter capitalized, as a heading or a sentence starts. */
export function sentenceCase(phrase: string): string {
  return phrase.charAt(0).toUpperCase() + phrase.slice(1);
}
