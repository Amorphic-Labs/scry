# scry

scry is a self-hosted web app that shows what your coding agents did, what it cost and where they got stuck. It reads the sessions that Claude Code, Codex, Antigravity and Grok Build save on your machine. Your agents keep working if scry stops.

> [!WARNING]
> **Public alpha.** Commands, settings and the API can change in any release. scry stores prompts and agent output as **plain text**. [Check who has access](#what-scry-stores-and-who-can-read-it) before installing.
>
> The current release, `v0.1.0-alpha.2`, has **no login**. Anyone who can reach its web port can read and delete your sessions. This page describes the next release, which adds sign-in. Until then, follow the [instructions for `v0.1.0-alpha.2`](https://github.com/Amorphic-Labs/scry/blob/v0.1.0-alpha.2/README.md).

![Usage over seven days, with cost by model, token counts, calls, sessions and cache hits](docs/images/usage.png)

## What it shows

If you leave agents running overnight, open **Usage** to see which models cost the most. Break down cost and tokens by account, repository, branch or pull request. scry estimates cost from token counts and model list prices. Your subscription bill can differ.

Open a session to read the conversation alongside a timeline of turns. You can see which tool failed, how long a model took to respond and where the agent waited for permission.

![A session timeline with model calls, tool calls, a hook, a failed subagent and a wait for permission, with costs and durations](docs/images/session.png)

The total covers the whole session tree, including subagents. The **Session** row can show a lower cost because it counts only the parent session. Both screenshots use invented data.

- See your agents' latest [quota readings](docs/data.md#quota-checks) and an estimate of whether your quota will last until the next reset.
- Find slow or failed model calls and compare time to first token and output speed.
- Check how often tools, skills, Model Context Protocol (MCP) servers and shell commands run or fail, and how much context they use.

Set monitors for in-app alerts when an agent loops, daily spending crosses a limit or an MCP server keeps failing. You can query session data with SQL or [let an agent query it over MCP](docs/harnesses.md#connect-an-agent-over-mcp).

## Requirements

- Linux on x86-64 or arm64, tested on Ubuntu 24.04 and 26.04. scry doesn't support macOS or Windows yet.
- Docker Engine 28.3.3 or later and Docker Compose 2.23.1 or later. You need to run `docker` without `sudo`. Older engines can expose the databases to your local network. Rootless Docker needs 29.5 or later.
- Free ports 4317 through 4321, 5432, 8123, 9000, 13133 and 14317 on `127.0.0.1`. You can [change the ports](docs/running.md#configuration).
- 10 GB free on Docker's disk (usually under `/var/lib/docker`), plus five times the size of your saved sessions during import. For Claude Code and Codex, estimate that size with `du -sh ~/.claude ~/.codex`. ClickHouse reserves 5 GiB of free space and refuses writes that would use it.
- About 400 MB of memory at rest and up to 1.2 GB during import.

## Install

To have a coding agent install scry, paste this into its chat.

```text
Install scry on this machine. Follow https://raw.githubusercontent.com/Amorphic-Labs/scry/main/llms-install.md
```

To install scry yourself, download the binary from [GitHub Releases](https://github.com/Amorphic-Labs/scry/releases), the only official source. These commands verify its checksum and install it in `~/.local/bin`.

```bash
file="scry-$(uname -m)-unknown-linux-musl.tar.gz"
url=https://github.com/Amorphic-Labs/scry/releases/latest/download
curl -fLO "$url/$file" -O "$url/SHA256SUMS" &&
  grep " $file\$" SHA256SUMS | sha256sum -c &&
  mkdir -p ~/.local/bin && tar -xzf "$file" -C ~/.local scry &&
  mv ~/.local/scry ~/.local/bin/scry
```

If your shell can't find `scry`, add `~/.local/bin` to your `PATH`. Start scry on the machine where your agents run.

```bash
scry up
```

The first start takes a few minutes to download the container images. Open the sign-in link in the terminal within 10 minutes. For another link, run `scry open`. On a remote machine, [use SSH or Tailscale](docs/running.md#open-scry-from-another-computer).

scry imports existing sessions automatically. The app shows how many are ready. Totals are incomplete until the import finishes.

In our test, 1.75 GB took about an hour. Importing a large history can keep a small machine's CPU busy for over an hour.

New and imported sessions can show zero model calls, tokens and cost for up to about two minutes while scry calculates them.

[Set up telemetry and hooks](docs/harnesses.md) for more detail on new sessions. To [run scry in the background](docs/running.md#run-in-the-background), stop it with <kbd>Ctrl</kbd>+<kbd>C</kbd> and install the systemd user service.

```bash
scry service install
```

## What scry stores and who can read it

scry keeps your sessions in local databases until you delete them. That can include file contents, command output and secrets. Even secrets the app hides on screen remain in the database. Allow 8 to 11 GiB a month if you run agents all day.

The web app, API and MCP server listen only on `127.0.0.1` and require [sign-in](docs/running.md#sign-in). Programs running under your user account can read the sign-in key and use it to read or delete any session. Keep the key and sign-in links private.

We never receive your data. There are no scry accounts, and we run no server. scry sends no usage telemetry. By default, [outbound connections](docs/data.md#what-leaves-your-machine) are limited to downloads and requests that agents connected over MCP send to their models.

scry never changes your agents' settings on its own. See [how long hooks can delay an agent](docs/data.md#how-scry-works) and [how to remove scry and its data](docs/running.md#remove-scry).

## Documentation

- [Harness setup](docs/harnesses.md) and [MCP connections](docs/harnesses.md#connect-an-agent-over-mcp)
- [Commands](docs/running.md), [configuration](docs/running.md#configuration), [release verification](SECURITY.md#verify-a-release) and [upgrades and rollback](docs/running.md#upgrade)
- [Delete a session](docs/data.md#delete-a-session), [purge a secret](docs/data.md#purge-a-secret) and [what survives deletion](docs/data.md#what-survives-deletion)

## Get help

Run `scry status` to find the problem and `scry logs scry` for the service logs. Before you [open an issue](https://github.com/Amorphic-Labs/scry/issues), remove private names, paths and secrets from anything you paste.

## Contributing

See [how to contribute](CONTRIBUTING.md). [Report security problems privately](SECURITY.md).

## License

Everything you can run on your own machine will stay free and open source. If we ever charge, it will be for a convenience like hosting.

Copyright 2026 Amorphic Labs and the scry contributors. scry is licensed under the [Apache License 2.0](LICENSE). Product names and logos belong to their owners. scry isn't affiliated with or endorsed by Anthropic, OpenAI, Google, xAI or any other company whose product it reads.
