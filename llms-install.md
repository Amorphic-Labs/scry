# Install scry for one user

Use the account that runs the coding agents (harnesses). Never expose a scry port to a network. Leave other tools' settings alone. Delete data or backups only on explicit request.

**These steps are for the release after `v0.1.0-alpha.2`.** While `v0.1.0-alpha.2` is the [latest release](https://github.com/Amorphic-Labs/scry/releases/latest), follow [its own steps](https://raw.githubusercontent.com/Amorphic-Labs/scry/v0.1.0-alpha.2/llms-install.md) instead. That release has no login, `scry open` or `scry mcp`.

## 1. Check the machine before making changes

If scry is already installed, ask whether to [upgrade](#upgrade-or-uninstall).

```bash
uname -sm
docker info --format '{{.ServerVersion}} {{json .SecurityOptions}} {{.DockerRootDir}}'
docker compose version --short
ss -ltn
df -h "$(docker info --format '{{.DockerRootDir}}')"
systemctl --user show-environment >/dev/null
```

- Require Linux on `x86_64` or `aarch64`, Docker Engine 28.3.3 or newer (29.5 for rootless), and Compose 2.23.1 or newer.
- Docker must work without `sudo`. If systemd is unavailable, ask the user to log in with a systemd user session.
- Check TCP ports 4317 through 4321, 5432, 8123, 9000, 13133 and 14317 on `127.0.0.1`. Include wildcard listeners. For conflicts, [change scry's ports](docs/running.md#configuration) after consent. Leave existing listeners running.
- Require 10 GB free on Docker's disk plus five times the saved session size. Estimate it with `du -sh` on the [harness folders](docs/harnesses.md) that exist.

If a check still fails, stop. Tell the user what failed and ask them to fix it.

## 2. Get consent

Tell the user that this alpha requires sign-in and stores prompts, output and secrets as plain text. Programs running as the user can read the key and use it to read or delete sessions. Any local program can send telemetry. The suggested settings redirect telemetry to scry and replace any other destination. They include raw Claude Code requests and responses.

If the user already requested these exact actions, the notice suffices. Otherwise get a yes before installation or harness changes. Check existing exporters and environment overrides first. **Always get explicit consent before replacing another telemetry destination.** If the user declines, leave that harness unchanged.

## 3. Install the release

Use an empty directory. Stop on any error.

```bash
file="scry-$(uname -m)-unknown-linux-musl.tar.gz"
url=https://github.com/Amorphic-Labs/scry/releases/latest/download
curl -fLO "$url/$file" -O "$url/SHA256SUMS" &&
  grep " $file\$" SHA256SUMS | sha256sum -c &&
  mkdir -p ~/.local/bin && tar -xzf "$file" -C ~/.local scry &&
  mv ~/.local/scry ~/.local/bin/scry
```

Run `export PATH="$HOME/.local/bin:$PATH"` in this shell. Check `scry --version`.

## 4. Start the service

The service saves the installing shell's `PATH` and [folder overrides](docs/running.md#change-the-folders-scry-reads). Use the user's login shell in their systemd session. Exclude temporary agent paths and overrides from this command's environment. Check that the shell still finds Docker and the intended harnesses. For Bash, use the following commands.

```bash
bash -lc '~/.local/bin/scry service install' &&
for i in {1..60}; do
  scry status >/dev/null && break
  sleep 5
done && scry status
```

The first start can take several minutes. Continue only when `scry status` exits 0. Otherwise inspect `scry logs scry` and `scry logs` for service and container errors. Report the failing component without copying private logs.

## 5. Enable telemetry and hooks

Run `scry harnesses --json`.

If a harness is missing, fix the paths. Repeat `scry service install` from the login shell. Run `systemctl --user restart scry`. Check again.

1. For each approved harness with `install.kind` equal to `found`, read `harnesses[].plan[]`. Check for conflicting destinations before editing.
2. Make a private backup of each existing `file` under a new name. Merge `text` into `file` as JSON or TOML. Preserve unrelated keys and hooks. Update existing scry hooks in place. Avoid duplicate tables and handlers.
3. Run `scry harnesses` again. All recommended settings for each approved harness must be on (`settings[].is_on` is `true`).
4. Antigravity needs no settings. For Grok Build, use the [log variables](docs/harnesses.md#grok-build) when starting it. scry cannot check them.

## 6. Check recording

In a trusted repository, run only the command for each approved harness. Ask the user to sign in if necessary.

```bash
claude -p 'Reply OK without using tools.'
codex exec 'Reply OK without using tools.'
agy --print 'Reply OK without using tools.'
grok -p 'Reply OK without using tools.'
```

Read recent sessions in Bash with tracing off. Never print the key or a sign-in link in chat. Pass the header through a file descriptor to keep the key out of process arguments.

```bash
url=$(scry status --server-url)
from=$(date -u -d '10 minutes ago' +%FT%TZ)
to=$(date -u +%FT%TZ)
curl -fsS -H @<(printf 'Authorization: Bearer %s' "$(scry open --key)") \
  "$url/api/v0/sessions?from=$from&to=$to&origin=all" |
  jq '.items[].session | {harness,start,llm_call_count,tokens,cost_estimated_nano_usd}'
```

Match each test by harness and start time. New and imported sessions can show zero calls, tokens and cost for about two minutes. Repeat the query until each test appears with its expected counts or two minutes pass. Then check settings and logs for missing results.

## 7. Offer MCP access

Explain that a connected agent can read every session, send data to its model and edit monitors. If the user agrees, [install the plugin or configure the client](docs/harnesses.md#connect-an-agent-over-mcp) to run `scry mcp`. Check that the agent can find `scry` on its `PATH`.

## 8. Report the result

Report the version, service health, URL from `scry status --server-url`, changed files, backup paths, setting counts, test results and MCP status. List any steps the user still needs to take.

- In Codex, run `/hooks` and trust the scry hook.
- Restart sessions that were running before the changes.
- Ask the user to run `scry open` on the machine running scry and open the link in their browser. For remote access, follow the [SSH or Tailscale instructions](docs/running.md#open-scry-from-another-computer).

## Upgrade or uninstall

Follow [Upgrade](docs/running.md#upgrade) from the same login environment.

To [uninstall](docs/running.md#remove-scry), first undo only the harness settings, hooks and MCP entries you added. Restore prior destinations. Let affected sessions finish. If the service exists, run `scry service uninstall`. Run `scry down` to keep the data. Use `scry down --delete-data --yes` only if the user explicitly requests deletion of the data and pre-migration snapshots.
