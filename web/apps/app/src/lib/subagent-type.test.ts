// @vitest-environment node
import { describe, expect, it } from "vite-plus/test";
import { subagentTypeName } from "./subagent-type";

describe("subagentTypeName", () => {
  it.each([
    ["general-purpose", "General purpose"],
    ["General-purpose", "General purpose"],
    ["claude-code-guide", "Claude Code guide"],
    ["statusline-setup", "Statusline setup"],
    ["code-reviewer", "Code reviewer"],
    ["test-runner", "Test runner"],
    ["code_reviewer", "Code reviewer"],
    ["explorer", "Explorer"],
    ["worker", "Worker"],
    ["default", "Default"],
    ["other", "Other"],
  ])("formats built-in and slug tag %s as %s", (raw, expected) => {
    expect(subagentTypeName(raw)).toBe(expected);
  });

  it.each([
    ["ci-investigator", "CI investigator"],
    ["pr-reviewer", "PR reviewer"],
    ["api-docs-writer", "API docs writer"],
    ["sql_optimizer", "SQL optimizer"],
    ["otel-inspector", "OTel inspector"],
    ["e2e-runner", "E2E runner"],
    ["qa", "QA"],
    ["sre", "SRE"],
    ["GraphQL-helper", "GraphQL helper"],
    ["PR-Reviewer", "PR Reviewer"],
    ["OAuth-client", "OAuth client"],
  ])("preserves acronyms and mixed casing in %s as %s", (raw, expected) => {
    expect(subagentTypeName(raw)).toBe(expected);
  });

  it.each([
    ["Explore", "Explore"],
    ["Plan", "Plan"],
    ["MyCustomAgent", "MyCustomAgent"],
    ["myCustomAgent", "myCustomAgent"],
    ["iOS", "iOS"],
    ["OAuth2", "OAuth2"],
    ["superpowers:code-reviewer", "superpowers:code-reviewer"],
    ["team/reviewer", "team/reviewer"],
    ["Custom Agent", "Custom Agent"],
    ["  Explore  ", "Explore"],
  ])("preserves user-defined and already-formatted name %s", (raw, expected) => {
    expect(subagentTypeName(raw)).toBe(expected);
  });

  it("distinguishes missing subagent types from a literal Other tag", () => {
    expect(subagentTypeName(null)).toBe("Unknown type");
    expect(subagentTypeName("")).toBe("Unknown type");
    expect(subagentTypeName("   ")).toBe("Unknown type");
    expect(subagentTypeName("other")).toBe("Other");
  });
});
