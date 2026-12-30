import type { StepDetailOutput, TimelineStepOutput, ToolCategoryOutput } from "@scry/api/model";
import { cn } from "cn";
import BotIcon from "lucide-react/icons/bot";
import CalendarClockIcon from "lucide-react/icons/calendar-clock";
import CircleDashedIcon from "lucide-react/icons/circle-dashed";
import FileDiffIcon from "lucide-react/icons/file-diff";
import FilePlusIcon from "lucide-react/icons/file-plus";
import FileTextIcon from "lucide-react/icons/file-text";
import FoldVerticalIcon from "lucide-react/icons/fold-vertical";
import GlobeIcon from "lucide-react/icons/globe";
import HourglassIcon from "lucide-react/icons/hourglass";
import ImageIcon from "lucide-react/icons/image";
import ListChecksIcon from "lucide-react/icons/list-checks";
import MessageCircleQuestionMarkIcon from "lucide-react/icons/message-circle-question-mark";
import MessagesSquareIcon from "lucide-react/icons/messages-square";
import PlugIcon from "lucide-react/icons/plug";
import SearchIcon from "lucide-react/icons/search";
import SparklesIcon from "lucide-react/icons/sparkles";
import TerminalIcon from "lucide-react/icons/terminal";
import TextSearchIcon from "lucide-react/icons/text-search";
import WebhookIcon from "lucide-react/icons/webhook";
import WrenchIcon from "lucide-react/icons/wrench";
import { timePart } from "./session-steps";
import type { TimePart } from "./session-steps";

// Each declared tool category's icon; a subagent or MCP call is drawn by what runs it instead.
const CATEGORY_ICONS = {
  shell: TerminalIcon,
  file_read: FileTextIcon,
  file_edit: FileDiffIcon,
  file_write: FilePlusIcon,
  code_search: TextSearchIcon,
  web_search: SearchIcon,
  web_fetch: GlobeIcon,
  plan: ListChecksIcon,
  question: MessageCircleQuestionMarkIcon,
  schedule: CalendarClockIcon,
  agent_message: BotIcon,
  image: ImageIcon,
  other: WrenchIcon,
} as const satisfies Record<ToolCategoryOutput, typeof WrenchIcon>;

// Every icon a step can take, by kind, by what runs a tool call, or by its declared category; a
// tool its harness doesn't declare is drawn apart from a declared `other`.
const STEP_ICONS = {
  ...CATEGORY_ICONS,
  undeclared: CircleDashedIcon,
  turn: MessagesSquareIcon,
  llm_call: SparklesIcon,
  subagent: BotIcon,
  mcp: PlugIcon,
  wait: HourglassIcon,
  hook_run: WebhookIcon,
  compaction: FoldVerticalIcon,
} as const satisfies Record<string, typeof WrenchIcon>;

function iconName(detail: StepDetailOutput): keyof typeof STEP_ICONS {
  if (detail.kind !== "tool_call") return detail.kind;
  if (detail.tool_kind === "subagent" || detail.tool_kind === "mcp") return detail.tool_kind;
  return detail.category ?? "undeclared";
}

/** A step's icon: its kind, or for a tool call what runs it or its declared category. */
export function StepIcon({ detail, className }: { detail: StepDetailOutput; className?: string }) {
  const Icon = STEP_ICONS[iconName(detail)];
  return (
    <Icon aria-hidden="true" className={cn("size-3.5 shrink-0 text-muted-foreground", className)} />
  );
}

/** How a wait on a person fills a bar or a swatch: an outlined hatch, as the time the agent stood still. */
export const WAITING_FILL = "hatch-waiting ring-1 ring-line-3 ring-inset";

/**
 * How each part of a session's time fills a bar or a swatch, in the trace's span colours: model
 * calls violet-blue, tools teal, subagents a lighter model tone, hooks purple, waits hatched.
 */
export const PART_FILLS = {
  model: "bg-span-llm",
  tools: "bg-span-tool",
  subagents: "bg-span-llm/45 ring-1 ring-span-llm ring-inset",
  waiting: WAITING_FILL,
  hooks: "bg-span-hook",
  between: "bg-bg-3",
} as const satisfies Record<TimePart, string>;

/**
 * How a step's bar fills: failed in `critical`, denied in `warning`, else its part's fill; a turn,
 * which only holds other steps, takes the turn tone.
 */
export function stepBarClass(step: TimelineStepOutput): string {
  if (step.status === "error") return "bg-critical";
  if (step.status === "denied") return "bg-warning";
  if (step.detail.kind === "turn") return "bg-span-turn";
  const part = timePart(step);
  return part === null ? "bg-span-turn" : PART_FILLS[part];
}
