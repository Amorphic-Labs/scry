# Set up your harnesses

scry automatically reads saved sessions from each coding agent, or harness, it finds. Those files contain conversations, tool calls and most token counts. Telemetry and hooks add timings, failed model calls and time spent waiting for permission in new sessions.

| Harness | Default folder | Optional setup |
|---|---|---|
| Claude Code | `~/.claude` | Telemetry and hooks in `settings.json` |
| Codex | `~/.codex` | Telemetry and hooks in `config.toml` |
| Antigravity | `~/.gemini` | None |
| Grok Build | `~/.grok` and `~/.cursor` for the local SDK | [OpenTelemetry logs](#grok-build) |

If you use [T3 Code](https://github.com/pingdotgg/t3code), scry also reads thread titles, branches and worktrees. You can [change where scry looks for files](running.md#change-the-folders-scry-reads).

## Claude Code and Codex

With scry running, open **Settings > Harnesses** or run `scry harnesses`. The command lists each harness and counts how many settings are on. Both show the exact text to add to each file and leave your settings unchanged. Use `scry harnesses --json` for scripts.

Before you edit, check where the harness sends telemetry now. The suggested settings redirect it to scry, which doesn't forward it to your existing destination. For Claude Code, they also enable [recording raw model requests and responses](data.md#what-scry-keeps).

Merge the suggested keys into any existing `env`, `hooks` or `otel` section. In Codex, run `/hooks` to trust the new hook. A running Codex app-server reads its telemetry settings at startup, so restart it once its active threads finish.

Run `scry harnesses` again to check that all settings are on. Start a new session and send a short prompt. Model calls, tokens and cost can show zero for about two minutes while scry calculates them.

If Claude Code shows **Set up** but telemetry is still missing, check for overrides. Managed settings can specify another endpoint. A setting for logs, metrics or traces alone, such as `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT`, can override the shared endpoint. A repository can also disable an exporter by setting `OTEL_LOGS_EXPORTER` to `none`, for example.

## Grok Build

Only OpenTelemetry logs give scry token counts and timings for individual Grok Build model calls. **Settings** can't check these variables. Start `grok` with them, substituting your [HTTP port](running.md#configuration) if you changed it.

```bash
GROK_EXTERNAL_OTEL=1 OTEL_LOGS_EXPORTER=otlp \
  OTEL_EXPORTER_OTLP_LOGS_PROTOCOL=http/protobuf \
  OTEL_EXPORTER_OTLP_LOGS_ENDPOINT=http://127.0.0.1:4318/v1/logs \
  grok
```

## Unmapped records

When a new harness version writes records scry doesn't understand, scry keeps them and raises the **Unmapped records** alert. [Upgrade scry](running.md#upgrade) when a release adds support. It processes those records again, including records from past sessions.

## Connect an agent over MCP

Connect an agent to ask questions such as "Which tools failed most often this week?" The Model Context Protocol (MCP) server lets the agent read **every session**. The agent can send what it reads to its model. It can create, change and delete monitors. MCP has no tool to delete sessions.

On the machine running scry, make sure `scry` is on the agent's `PATH`. The Claude Code and Codex plugins run `scry mcp`. It reads the configured web port and adds the sign-in key to each request, so neither goes in the agent's settings.

For Claude Code, install the plugin.

```bash
claude plugin marketplace add Amorphic-Labs/scry && claude plugin install scry@scry
```

For Codex, run this command.

```bash
codex plugin marketplace add Amorphic-Labs/scry && codex plugin add scry@scry
```

To update an installed plugin, run the matching command and restart your agent.

- For [Claude Code](https://code.claude.com/docs/en/plugins/install), run `claude plugin update scry@scry`.
- For [Codex](https://developers.openai.com/codex/cli/reference/#codex-plugin), run `codex plugin marketplace upgrade scry && codex plugin add scry@scry`.

For other local clients, choose standard input and output (stdio). Set the command to `scry` and its only argument to `mcp`. Replace any existing scry URL with this command.

On another machine, use Streamable HTTP at `<address>/mcp` with the header `Authorization: Bearer <key>`. Use the [SSH tunnel or tailnet HTTPS address](running.md#open-scry-from-another-computer) without the sign-in code. Get the key with `scry open --key` on the server. Give it only to clients you trust with the full API, including session deletion.
