import type { ToolCategoryOutput } from "@scry/api/model";
import { z } from "zod";

const toolArgumentsSchema = z.record(z.string(), z.unknown());

/**
 * A tool call's string arguments by name, from the JSON text the model sent; empty when the text
 * isn't a JSON object. Only strings name what a call acted on (a path, a command, a pattern).
 */
export function toolArguments(input: string): ReadonlyMap<string, string> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(input);
  } catch {
    // A model can send arguments that aren't JSON; the call then shows no summary.
    return new Map();
  }
  const fields = toolArgumentsSchema.safeParse(parsed);
  if (!fields.success) return new Map();
  return new Map(
    Object.entries(fields.data).flatMap(([name, value]) =>
      typeof value === "string" ? [[name, value] as const] : [],
    ),
  );
}

/** `json` indented, or as written where it isn't JSON. */
export function indentedJson(json: string): string {
  try {
    return JSON.stringify(JSON.parse(json), null, 2);
  } catch {
    // Text that isn't JSON, such as arguments a model sent malformed, shows as written.
    return json;
  }
}

/**
 * A tool call's arguments as its opened line shows them: a shell call's, labeled "Command", as
 * `$ command` with any other arguments under it as indented JSON; every other call's, labeled
 * "Arguments", as indented JSON.
 */
export function callInput(
  tool: { readonly category: ToolCategoryOutput | null } | null,
  input: string,
): { readonly label: string; readonly text: string } {
  const args = toolArguments(input);
  const commandKey =
    tool?.category === "shell" ? ["command", "cmd"].find((key) => args.has(key)) : undefined;
  const command = commandKey === undefined ? undefined : args.get(commandKey);
  if (commandKey === undefined || command === undefined) {
    return { label: "Arguments", text: indentedJson(input) };
  }
  // `toolArguments` read a JSON object, so the input parses to one here.
  const fields = toolArgumentsSchema.parse(JSON.parse(input));
  const others = Object.entries(fields).filter(([name]) => name !== commandKey);
  const text =
    others.length === 0
      ? `$ ${command}`
      : `$ ${command}\n\n${JSON.stringify(Object.fromEntries(others), null, 2)}`;
  return { label: "Command", text };
}
