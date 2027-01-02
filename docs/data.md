# Stored data and deletion

Anyone with your [sign-in key](running.md#sign-in) can read and delete all your sessions. Programs running under your user account can read the key from disk. Any program on the machine can send telemetry to scry without the key.

## What scry keeps

scry stores the records it receives as plain text until you delete them. They can contain prompts, responses, file contents and command output. With the [suggested Claude Code settings](harnesses.md#claude-code-and-codex), they also include the raw requests and responses for model calls. If you run agents all day, allow 8 to 11 GiB a month.

The app masks common secret formats, including API keys, private keys and passwords in URLs. It displays the matching rule until you reveal the value. The original stays in storage.

A password made of ordinary words can go undetected. The app doesn't mask hook commands, branch names, folder paths or session and pull request titles.

## What leaves your machine

The `scry` program connects only to services on your machine. The web app loads nothing from other sites. scry disables ClickHouse crash reports.

- You download scry from GitHub. If you install the optional MCP plugin, your agent fetches it from GitHub too.
- Docker downloads the ClickHouse, Postgres and OpenTelemetry Collector images from Docker Hub.
- An [agent you connect over MCP](harnesses.md#connect-an-agent-over-mcp) can send what it reads from any session to its model.

If we add a feature that sends data off your machine, we'll describe it in the release notes and leave it off until you turn it on.

### Quota checks

Quota checks are off by default. scry reads the limits Codex saves in session files and the usage Claude Code caches in `.claude.json`. It doesn't start either agent or contact a provider for these readings.

Readings can go stale when you stop using an agent. If you've only run `claude --print`, you may have no cached reading at all.

For some calls, scry needs a reading before and after the call to tell plan usage from extra usage. Without those readings, scry may show unknown billing for more calls.

To enable both checks, set `check_quota = true` under `[agent]` in [`~/.config/scry/config.toml`](running.md#configuration) and restart scry. Both checks use your installed agents and send no prompt.

- If you signed in to Codex with ChatGPT, scry runs `codex app-server` every 5 minutes to check your quota with OpenAI.
- If you're signed in to Claude Code and its cached quota is missing or over 10 minutes old, scry runs `claude --print` to request fresh usage from Anthropic.

## Delete a session

With scry running, open the session and copy its ID from the URL after `/sessions/`. Replace `session_id` with that ID.

```bash
scry purge session session_id
```

scry removes the session's raw records and the rows, links and index entries it built from them. Subagents and forks have their own session IDs. Purge each separately.

On a nearly full disk, the deleted raw records are hidden at once but stay on disk until more than twice the size of that day's raw data is free.

Both session and secret purges run in the background. The command prints the purge ID and the API path to check its progress. Open that path in a signed-in browser or send the [sign-in key](running.md#sign-in) with the request.

## Purge a secret

Replace the exposed credential even if you purge it. A secret purge masks copies in stored logs and spans. Copies can survive in a process command line or other fields listed by `scry purge secret --help`. If the record belongs to a session, you can purge the session. Some records, such as Codex metrics, have no session to purge.

> [!WARNING]
> **Paste only a single line.** The shell can execute later lines as commands. For a multiline private key, [purge the sessions](#delete-a-session) that contain it.

With scry running, use the rule name in the app's mask. For `[secret:github-pat:0]`, the rule is `github-pat`. Run this line in Bash or Zsh with the matching rule, then paste the secret and press <kbd>Enter</kbd>. The value stays out of shell history.

```bash
(read -rs secret && printf %s "$secret" | scry purge secret --rule github-pat)
```

## What survives deletion

Neither purge changes backups or the harness's own files. A [restore](running.md#back-up-and-restore) can bring back deleted data from the backup. The next start also rereads saved sessions. Remove the source file from the harness too if you want to prevent reimport.

## How scry works

scry reads saved sessions and receives telemetry. It never sits between an agent and its model.

With the [suggested hooks](harnesses.md#claude-code-and-codex), your agent runs `scry hook` on events such as a tool call. The hook writes each event to a local file of its own, and scry looks for new files every 50 ms. If scry is stopped, the files wait until it starts again, up to about 100 MB of them. `scry status` shows how many wait or were dropped. The hook returns success even if it can't save the event.

The suggested settings also limit how long your agent waits if the command hangs. Claude Code waits at most 5 seconds per hook. Codex runs hooks in the background except at `SessionEnd`, when it waits at most 3 seconds.

```mermaid
flowchart LR
    H[Harnesses] -->|saved sessions, telemetry, hooks| A[Agent]
    A --> C[OpenTelemetry Collector]
    C --> R[(ClickHouse)]
    R <--> S[Server]
    S <--> P[(Postgres)]
    S --> W[Web app, API, MCP]
```

The `scry` process runs both the collection agent and the web server. The OpenTelemetry Collector, ClickHouse and Postgres run in containers on the same machine.

scry keeps the original records in ClickHouse and builds session timelines and usage figures from them. When a release changes how scry interprets a record, it can recalculate past sessions from those originals.

The SQL tools expose selected tables and views. They exclude raw records and the underlying content tables.
