import type { TimelineStepOutput } from "@scry/api/model";
import CheckIcon from "lucide-react/icons/check";
import CircleIcon from "lucide-react/icons/circle";
import LoaderIcon from "lucide-react/icons/loader";
import type { ComponentProps, ReactNode } from "react";
import { z } from "zod";
import { CodeBlock } from "#/components/ui/code-block";
import { SecretCode } from "./secret-code";
import { callInput } from "#/lib/tool-arguments";

type ToolCall = Extract<TimelineStepOutput["detail"], { kind: "tool_call" }>;

const PLAN_STATUS = {
  pending: { icon: CircleIcon, label: "Pending" },
  in_progress: { icon: LoaderIcon, label: "In progress" },
  completed: { icon: CheckIcon, label: "Completed" },
} as const;

interface ToolBodyProps {
  tool: Pick<ToolCall, "tool_kind" | "category"> | null;
  kind: "input" | "result";
  code: string;
  source: ComponentProps<typeof SecretCode>["source"];
  /** Sets plain code under the label it belongs to, as `CodeBlock`'s `inset` does; rich bodies keep their bands. */
  inset?: string;
  /** Opens every block with its lines wrapped, for a narrow column such as a side panel. */
  isWrappedAtFirst?: boolean;
  /** Whether a title above the block already names it, so the body adds none of its own. */
  isTitled?: boolean;
}

/** Shared opened tool presentation; substitution and reveal stay inside the full-source boundary. */
export function ToolBody({
  tool,
  kind,
  code,
  source,
  inset,
  isWrappedAtFirst = false,
  isTitled = false,
}: ToolBodyProps) {
  const isRich =
    tool !== null &&
    tool.tool_kind !== "mcp" &&
    tool.tool_kind !== "subagent" &&
    tool.category !== null &&
    ["file_edit", "file_read", "code_search", "web_search", "plan"].includes(tool.category);
  return (
    <SecretCode
      code={code}
      source={source}
      inset={inset}
      isWrappedAtFirst={isWrappedAtFirst}
      {...(kind === "input" && !(isRich && tool.category === "file_edit" && isRawPatch(code))
        ? { showJson: (json: string) => callInput(tool, json).text }
        : {})}
      {...(isRich
        ? {
            renderCode: (displayed: string) =>
              kind === "input" ? (
                <RichInput
                  code={displayed}
                  category={tool.category}
                  inset={inset}
                  isWrappedAtFirst={isWrappedAtFirst}
                  isTitled={isTitled}
                />
              ) : (
                <>
                  {!isTitled && (
                    <BodyLabel>
                      {tool.category === "code_search" || tool.category === "web_search"
                        ? "Search result"
                        : "Recorded result"}
                    </BodyLabel>
                  )}
                  <CodeBlock code={displayed} isWrappedAtFirst={isWrappedAtFirst} />
                </>
              ),
          }
        : {})}
    />
  );
}

/** A rich call's request in labelled bands; arguments it can't read stay plain code, inset. */
function RichInput({
  code,
  category,
  inset,
  isWrappedAtFirst,
  isTitled,
}: {
  code: string;
  category: ToolCall["category"];
  inset: string | undefined;
  isWrappedAtFirst: boolean;
  isTitled: boolean;
}) {
  if (category === "file_edit" && isRawPatch(code)) {
    return (
      <>
        {!isTitled && <BodyLabel>Requested change</BodyLabel>}
        <CodeBlock code={code} isWrappedAtFirst={isWrappedAtFirst} />
      </>
    );
  }
  const fields = argumentFields(code);
  const body = requestBody(fields, category, { isWrappedAtFirst, isTitled });
  if (body === null)
    return (
      <CodeBlock
        code={code}
        {...(inset === undefined ? {} : { inset })}
        isWrappedAtFirst={isWrappedAtFirst}
      />
    );
  return (
    <>
      {body}
      <details className="min-w-0 border-t border-line">
        <summary className="px-5 py-2 text-xs text-muted-foreground">Complete arguments</summary>
        <CodeBlock code={code} isWrappedAtFirst={isWrappedAtFirst} />
      </details>
    </>
  );
}

function argumentFields(code: string): Record<string, unknown> | null {
  let parsed: unknown;
  try {
    parsed = JSON.parse(code);
  } catch (cause) {
    if (cause instanceof SyntaxError) return null;
    throw cause;
  }
  const fields = z.record(z.string(), z.unknown()).safeParse(parsed);
  return fields.success ? fields.data : null;
}

function isRawPatch(code: string): boolean {
  return code.startsWith("*** Begin Patch\n") || code.startsWith("--- ");
}

function requestBody(
  fields: Record<string, unknown> | null,
  category: ToolCall["category"],
  { isWrappedAtFirst, isTitled }: { isWrappedAtFirst: boolean; isTitled: boolean },
): ReactNode {
  if (fields === null) return null;
  if (category === "file_edit") {
    if (typeof fields["old_string"] === "string" && typeof fields["new_string"] === "string") {
      return (
        <>
          {!isTitled && <BodyLabel>Requested change</BodyLabel>}
          {typeof fields["file_path"] === "string" && (
            <CodeBlock code={fields["file_path"]} isWrappedAtFirst={isWrappedAtFirst} />
          )}
          {fields["old_string"] === fields["new_string"] && (
            <BodyLabel>No text change requested</BodyLabel>
          )}
          <div className="text-critical [&_pre]:text-inherit">
            <BodyLabel>Removed text</BodyLabel>
            <CodeBlock code={fields["old_string"]} isWrappedAtFirst={isWrappedAtFirst} />
          </div>
          <div className="text-primary [&_pre]:text-inherit">
            <BodyLabel>Inserted text</BodyLabel>
            <CodeBlock code={fields["new_string"]} isWrappedAtFirst={isWrappedAtFirst} />
          </div>
        </>
      );
    }
    const patch = fields["patch"] ?? fields["input"];
    if (typeof patch === "string")
      return (
        <>
          {!isTitled && <BodyLabel>Requested change</BodyLabel>}
          <CodeBlock code={patch} isWrappedAtFirst={isWrappedAtFirst} />
        </>
      );
  }
  if (category === "file_read") {
    const path = fields["file_path"] ?? fields["path"];
    if (typeof path !== "string") return null;
    if (
      ["offset", "limit"].some(
        (key) => fields[key] !== undefined && typeof fields[key] !== "number",
      )
    )
      return null;
    const request = [
      path,
      ...["offset", "limit"].flatMap((key) =>
        typeof fields[key] === "number" ? [`${key}: ${String(fields[key])}`] : [],
      ),
    ].join("\n");
    return (
      <>
        {!isTitled && <BodyLabel>Read request</BodyLabel>}
        <CodeBlock code={request} isWrappedAtFirst={isWrappedAtFirst} />
      </>
    );
  }
  if (category === "code_search" || category === "web_search") {
    const pattern = fields["pattern"] ?? fields["query"];
    if (typeof pattern !== "string") return null;
    const request = [
      pattern,
      ...["path", "scope"].flatMap((key) =>
        typeof fields[key] === "string" ? [`${key}: ${fields[key]}`] : [],
      ),
    ].join("\n");
    return (
      <>
        {!isTitled && <BodyLabel>Search request</BodyLabel>}
        <CodeBlock code={request} isWrappedAtFirst={isWrappedAtFirst} />
      </>
    );
  }
  if (category === "plan" && Array.isArray(fields["plan"])) {
    const plan: unknown[] = fields["plan"];
    if (!plan.every(isPlanStep)) return null;
    return (
      <>
        {!isTitled && <BodyLabel>Submitted plan</BodyLabel>}
        {plan.length === 0 && <BodyLabel>No steps submitted</BodyLabel>}
        <ol className="min-w-0 px-5 panel-section text-xs">
          {plan.map((entry, index) => {
            const { icon: Icon, label } = PLAN_STATUS[entry.status];
            return (
              // oxlint-disable-next-line react/no-array-index-key -- submitted steps have no IDs and preserve their recorded order
              <li key={index} className="flex items-start gap-2 py-1">
                <Icon
                  aria-hidden="true"
                  className="mt-0.5 size-3.5 shrink-0 text-muted-foreground"
                />
                <span className="min-w-0 wrap-anywhere">
                  {entry.step}
                  <span className="block text-muted-foreground">{label}</span>
                </span>
              </li>
            );
          })}
        </ol>
      </>
    );
  }
  return null;
}

function isPlanStep(
  entry: unknown,
): entry is { step: string; status: "pending" | "in_progress" | "completed" } {
  return (
    typeof entry === "object" &&
    entry !== null &&
    "step" in entry &&
    typeof entry.step === "string" &&
    "status" in entry &&
    (entry.status === "pending" || entry.status === "in_progress" || entry.status === "completed")
  );
}

function BodyLabel({ children }: { children: ReactNode }) {
  return <p className="panel-title">{children}</p>;
}
