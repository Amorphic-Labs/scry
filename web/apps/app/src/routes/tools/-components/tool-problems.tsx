import { cn } from "cn";
import { formatBytes, formatValue } from "#/components/charts/format";
import { Status } from "#/components/ui/status";
import { kitValue } from "#/lib/metric-units";
import { countOrDash, durationOrDash } from "./tool-format";
import type { CallFacts, Problem } from "./tool-rows";

/** What is wrong, in words that carry the numbers `problem` was found from. */
function detailOf(problem: Problem, facts: CallFacts): string {
  switch (problem.label) {
    case "Failing":
      return `${formatValue(kitValue(facts.failureRate ?? 0, "ratio"), "percent")} of calls failed, ${countOrDash(facts.failures)} of ${countOrDash(facts.calls)}`;
    case "Slower":
      return `p95 ${durationOrDash(facts.p95Ms)}, up from ${durationOrDash(facts.previousP95Ms)} in the compared period`;
    case "Often denied":
      return `${countOrDash(facts.denied)} of ${countOrDash(facts.calls)} calls denied`;
    case "Large results":
      return `p95 result ${formatBytes(facts.resultBytesP95 ?? 0)}`;
    default: {
      const unknown: never = problem.label;
      throw new Error(`cannot describe problem ${String(unknown)}`);
    }
  }
}

interface ToolProblemsProps {
  problems: readonly Problem[];
  facts: CallFacts;
}

/** A tool's problems, one status line each on its status tint: the label, then what is wrong. */
export function ToolProblems({ problems, facts }: ToolProblemsProps) {
  return (
    <ul>
      {problems.map((problem) => (
        <li
          key={problem.label}
          className={cn(
            "flex min-h-8 items-center gap-x-3 border-t border-line px-5 text-sm text-fg-1 max-sm:flex-col max-sm:items-start max-sm:gap-y-0.5 max-sm:py-1.5",
            problem.level === "critical" ? "bg-critical-tint" : "bg-warning-tint",
          )}
        >
          <span className="w-42 shrink-0 font-medium">
            <Status level={problem.level} label={problem.label} />
          </span>
          <span className="min-w-0 truncate max-sm:whitespace-normal">
            {detailOf(problem, facts)}
          </span>
        </li>
      ))}
    </ul>
  );
}
