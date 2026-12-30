// @vitest-environment node
import { describe, expect, it } from "vite-plus/test";
import { surfaceName } from "./surface-name";

describe("surfaceName", () => {
  it.each([
    ["cli", "CLI"],
    ["CLI", "CLI"],
    ["t3-code", "T3 Code"],
    ["t3code", "T3 Code"],
    ["T3 Code", "T3 Code"],
    ["cursor", "Cursor"],
    ["vscode", "VS Code"],
    ["VS Code", "VS Code"],
    ["claude-vscode", "Claude VS Code"],
    ["claude-desktop", "Claude Desktop"],
    ["codex_cli_rs", "Codex CLI"],
    ["codex-tui", "Codex TUI"],
    ["codex_exec", "Codex exec"],
    ["codex-app-server", "Codex app server"],
    ["codex_sdk_ts", "Codex SDK TS"],
    ["sdk-cli", "SDK CLI"],
    ["sdk-ts", "SDK TS"],
    ["sdk-py", "SDK Python"],
    ["desktop", "Desktop"],
    ["exec", "Exec"],
    ["local-agent", "Local agent"],
    ["web", "Web"],
    ["mcp", "MCP"],
  ])("formats known surface %s as %s", (raw, expected) => {
    expect(surfaceName(raw)).toBe(expected);
  });

  it.each([
    ["ci-runner", "CI runner"],
    ["custom_ide", "Custom IDE"],
    ["MyApp-CLI", "MyApp CLI"],
    ["MyWrapper", "MyWrapper"],
    ["myWrapper", "myWrapper"],
    ["acme:launcher", "acme:launcher"],
    ["Custom Launcher", "Custom Launcher"],
    ["terminal", "Terminal"],
  ])("preserves acronyms and user-defined names for %s", (raw, expected) => {
    expect(surfaceName(raw)).toBe(expected);
  });

  it("distinguishes missing surfaces from a literal Other tag", () => {
    expect(surfaceName(null)).toBe("Unknown");
    expect(surfaceName("")).toBe("Unknown");
    expect(surfaceName("   ")).toBe("Unknown");
    expect(surfaceName("other")).toBe("Other");
  });
});
