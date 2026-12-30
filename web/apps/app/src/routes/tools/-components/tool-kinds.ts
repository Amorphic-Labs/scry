import BotIcon from "lucide-react/icons/bot";
import PlugIcon from "lucide-react/icons/plug";
import SparklesIcon from "lucide-react/icons/sparkles";
import TerminalIcon from "lucide-react/icons/terminal";
import WebhookIcon from "lucide-react/icons/webhook";
import WrenchIcon from "lucide-react/icons/wrench";
import type { RowKind } from "./tool-queries";

/** Each kind's name in the table's filter and the page's chip, and the icon its rows wear. */
export const KINDS = {
  builtin: { label: "Built-in", chip: "Built-in tool", Icon: WrenchIcon },
  shell: { label: "Shell programs", chip: "Shell program", Icon: TerminalIcon },
  mcp: { label: "MCP servers", chip: "MCP server", Icon: PlugIcon },
  skill: { label: "Skills", chip: "Skill", Icon: SparklesIcon },
  subagent: { label: "Subagent types", chip: "Subagent type", Icon: BotIcon },
  hook: { label: "Hooks", chip: "Hook", Icon: WebhookIcon },
} as const satisfies Record<RowKind, { label: string; chip: string; Icon: typeof WrenchIcon }>;
