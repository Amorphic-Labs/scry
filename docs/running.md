# Run scry

After [installation](../README.md#install), run `scry up` in a terminal and open the [sign-in link](#sign-in) it prints. If a port is in use, [change it in the configuration file](#configuration).

## Commands

| Command | What it does |
|---|---|
| `scry up` | Runs scry in this terminal. <kbd>Ctrl</kbd>+<kbd>C</kbd> stops the process and leaves the containers running. |
| `scry open` | Prints sign-in links and tries to open the first in your browser if you have a desktop. |
| `scry open --key` | Prints the sign-in key for this installation. |
| `scry mcp` | Passes an [MCP client's messages](harnesses.md#connect-an-agent-over-mcp) to the running server. |
| `scry service install` | Installs and starts the [systemd user service](#run-in-the-background). |
| `scry status` | Reports each component's health and free disk space. |
| `scry harnesses` | Lists detected harnesses, setting counts and edits for each file. Requires a running server and changes nothing. Add `--json` for scripts. |
| `scry logs` | Prints the container logs. Use `scry logs scry` for the service log. |
| `scry down` | Stops scry and removes its containers. Your data stays in the volumes. |
| `scry backup` | [Backs up both databases](#back-up-and-restore) after `scry down`. |
| `scry restore backup_name` | Replaces both databases from a backup after `scry down`. |
| `scry purge session session_id` | [Deletes one session](data.md#delete-a-session) while scry runs. |
| `scry purge secret --rule rule_name` | Reads a [secret from standard input](data.md#purge-a-secret) and masks it in logs and spans. |
| `scry replay --all` | Reprocesses all stored records in the background. The raw records stay unchanged. |

If `scry status` reports healthy components but a new or imported session shows zero model calls, tokens and cost, give scry about two minutes to calculate them. Then [check the harness settings](harnesses.md).

## Sign in

Run `scry open` on the machine running scry. It prints a local link (`http://127.0.0.1:4320` by default) and one for each address where Tailscale Serve proxies scry at `/`. Keep the links private. Anyone who opens one within 10 minutes signs in.

Sign in separately for `127.0.0.1`, `localhost` and your tailnet name. Each sign-in lasts 90 days. When you visit, scry renews the cookie if it's more than a day old.

To sign in without a link, for example on a phone, enter the key from `scry open --key` on the sign-in page. The key never expires. Keep it in a password manager. Programs send it with each API request as `Authorization: Bearer <key>`.

To sign out every browser and program, delete **only the `SCRY_SIGN_IN_KEY` line** from `~/.local/state/scry/secrets.env`. Keep the database passwords. Run `systemctl --user restart scry` or stop and rerun `scry up`. scry creates a new key and rejects the old key, links and cookies.

## Open scry from another computer

On your computer, replace `remote_host` with the SSH name of the machine running scry.

```bash
ssh -L 4320:127.0.0.1:4320 remote_host
```

Run `scry open` in that SSH session. Leave the tunnel running and open the full `127.0.0.1` link on your computer.

If both devices use Tailscale, [Tailscale Serve](https://tailscale.com/kb/1312/serve) makes scry available over HTTPS only on your tailnet. Browsers send cookies to every port on a hostname. If the machine serves other apps under its name, give scry its own name with a [Tailscale Service](https://tailscale.com/kb/1552/tailscale-services).

To use the machine's own name, run these commands on the machine running scry. Substitute your web port if you changed it.

```bash
tailscale serve --bg 4320
scry open
```

Open the tailnet link on your other device. Its address is `https://<machine>.<tailnet-dns-name>`, where the full tailnet DNS name ends in `ts.net`.

## Run in the background

Stop `scry up` with <kbd>Ctrl</kbd>+<kbd>C</kbd>. Install the systemd user service from your usual shell so it inherits your paths.

```bash
scry service install
```

The service normally starts at login and stops at logout. To start at boot and keep it running after logout, run `loginctl enable-linger "$USER"` once. After `scry down`, start the service again with `systemctl --user start scry`.

## Configuration

To change any of these defaults, create `~/.config/scry/config.toml` with just the sections and keys you need. If Postgres already uses port 5432, set `postgres_port` under `[stores]` to a free port.

```toml
[server]
port = 4320                   # the web app, the API and the MCP server
admin_port = 4321

[agent]
otlp_http_port = 4318         # telemetry from harnesses, over HTTP
otlp_grpc_port = 4317         # telemetry from harnesses, over gRPC
hook_port = 4319              # hook events
check_quota = false           # check quota through Codex and Claude Code
# person = "you@example.com"  # assigns usage to a person (default: Git email)

[stores]
clickhouse_http_port = 8123
clickhouse_native_port = 9000
postgres_port = 5432

[collector]
otlp_grpc_port = 14317
health_port = 13133
```

Restart the service with `systemctl --user restart scry`, or stop and rerun `scry up` in your terminal. After changing an agent port, copy the updated settings from **Settings > Harnesses** or `scry harnesses` into each harness. For [Grok Build](harnesses.md#grok-build), update the log endpoint yourself. If you change the web port, `scry mcp` reads it the next time your agent starts it.

### Change the folders scry reads

Set the variable in the shell that starts scry.

| Folder | Variable |
|---|---|
| Claude Code | `CLAUDE_CONFIG_DIR` |
| Codex | `CODEX_HOME` |
| Antigravity | `SCRY_GEMINI_HOME` |
| Grok Build | `GROK_HOME` |
| Grok Build local SDK | `SCRY_CURSOR_HOME` |
| T3 Code | `SCRY_T3CODE_DIR` |

The service saves these values at install time. After changing one, run `scry service install && systemctl --user restart scry` from that shell.

## Back up and restore

Stop scry and back up both databases. The default backup directory is `~/.local/state/scry/backups`.

```bash
scry down && scry backup
```

The command prints the backup path. Keep that folder private because it also contains `secrets.env`.

**Restoring replaces both databases.** Substitute the folder name alone for `backup_name`.

```bash
scry down && scry restore backup_name
```

Start scry again with `scry up` or `systemctl --user start scry`. It rereads saved sessions, so [deleted data can return](data.md#what-survives-deletion). Telemetry recorded since the backup and held only in the databases is lost.

## Upgrade

scry doesn't check for updates. To get release notifications, choose **Watch > Custom > Releases** on the [repository page](https://github.com/Amorphic-Labs/scry).

[Make a backup](#back-up-and-restore) first if you might go back. An older release can refuse to start after a database migration. Before applying migrations to an existing install, `scry up` takes a snapshot whose name ends in `-pre-migration`. It keeps the newest two. Upgrades without migrations take no snapshot.

Repeat the [download and install block](../README.md#install). For the service, update its unit and restart it.

```bash
scry service install && systemctl --user restart scry
```

If you run scry in a terminal, stop the old process and run `scry up` again.

At startup, scry creates a sign-in key if you don't have one. Run `scry open` to sign in. If an agent connects over MCP by URL without a key, [update its plugin or switch to `scry mcp`](harnesses.md#connect-an-agent-over-mcp).

### Go back to an earlier release

1. Run `scry down`.
2. Repeat the [download and install block](../README.md#install) with `url=https://github.com/Amorphic-Labs/scry/releases/download/release_tag`. Replace `release_tag` with the full tag, including the leading `v`.
3. If you go back to `v0.1.0-alpha.2` or earlier, delete **only the `SCRY_SIGN_IN_KEY` line** from `~/.local/state/scry/secrets.env`. Those releases refuse a file with a key they don't know.
4. Run `scry restore backup_name` with the name of a backup from before the upgrade.
5. Start scry again. The same [restore limits](#back-up-and-restore) apply.

## Remove scry

We tested installing and removing scry on a clean Ubuntu 24.04 machine.

1. Let active sessions finish so their hooks don't call a missing binary. Remove scry's hooks and telemetry settings and restore any previous telemetry destination. Remove any scry plugin, marketplace or MCP connection you added.
2. Run `scry service uninstall` if you installed the service.
3. To keep your data, run `scry down && scry backup` and copy the backup outside scry's state directory.
4. Run `scry down --delete-data` and type `yes` to confirm. This deletes both database volumes, the collector queue, the agent's state and its queued records. You can't restore a `-pre-migration` snapshot after this step because part of it lives in the ClickHouse volume.

Delete the remaining files and Docker network. **This removes all remaining backups in the state directory.** If you set `XDG_STATE_HOME` or `XDG_CONFIG_HOME`, use the `scry` folders there.

```bash
rm -rf ~/.local/bin/scry ~/.local/state/scry ~/.config/scry
docker network rm scry
```

Delete the archive and `SHA256SUMS` from the [install step](../README.md#install) if you still have them. If no other project uses these images, you can remove them too.

```bash
docker image rm \
  clickhouse/clickhouse-server@sha256:de3e47c64078aa196dae2349e048fc98ba81947f651f5c20e06e46baea8ae40a \
  postgres@sha256:6ffe8a1f493d046f17c6ba72238347d9b9c63bf90d1dd385ecee394942eaf8bc \
  otel/opentelemetry-collector-contrib@sha256:340c9ca6a36617084c6661bdc4f0fe92b7cda5a805d61673ec8db375fddc522b
```
