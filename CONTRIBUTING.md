# Contributing

Bug reports and pull requests are welcome. For anything larger than a fix, open an issue first, so we can agree on the approach before you write the code. scry has one maintainer, so an answer can take a week or more.

## Report a bug

Include the output of `scry --version` and `scry status`, what you did, what you expected and what happened. scry's logs and data can hold your prompts and secrets, so read anything you paste and replace private content with invented text. Report a security problem as [SECURITY.md](SECURITY.md) describes.

## Set up

You need Linux, Docker, a C compiler, `make`, `openssl`, `jq`, `python3`, `xxd`, `zstd`, [mise](https://mise.jdx.dev) activated in your shell, [rustup](https://rustup.rs) and [Vite+](https://viteplus.dev). The repository pins the version of every other tool.

Before running `just dev`, unset any [folder overrides](docs/running.md#change-the-folders-scry-reads) such as `CODEX_HOME` that point to real sessions. The app shows synthetic data by default, but the development server can import those sessions into its databases.

```bash
mise trust && mise install   # trust the repository's mise config and install the pinned tools
just setup                   # install the web dependencies and the pre-commit hook
just dev                     # run the web app on synthetic data, with its own scry beside your install
```

The first `just dev` compiles all of scry.

`just dev` serves the app through [Portless](https://github.com/vercel-labs/portless), which adds a local certificate authority on its first run and may ask for your password.

To work on the web app alone, without Docker or Rust, run `vp install` in `web/` and then `vp dev` in `web/apps/app/`. It serves the same synthetic data.

`just install-from-source` builds scry and installs it into `~/.local/bin`. `just --list` shows every other recipe.

## Make a change

To find where your change belongs, follow [one Claude Code reply from the session file to the Usage page](docs/architecture.md).

1. Fork the repository and work on a branch, with one change per pull request.
2. For a small fix, follow the code around it. For anything larger, read `STYLE.md` and the style file of the language you change: `crates/STYLE.md` for Rust, `web/STYLE.md` for TypeScript, and `web/DESIGN.md` for a change people can see in the app. `AGENTS.md` explains the project's vocabulary, its layout and the traps in it.
3. Add a test that fails without your change.
4. Use invented data in tests and fixtures. Never commit a real transcript, hostname, path or account id.
5. Run `just check-changed`, which runs the checks your branch's changes need. If you changed only `web/` and don't have Rust, run `mise trust && mise install just` and then `just web-check` instead.
6. Title the pull request in [Conventional Commits](https://www.conventionalcommits.org) form, such as `fix(agent): resume a truncated transcript`. The title becomes the commit on `main`.

A maintainer has to approve each CI run on a pull request from outside the organization.

## Use a coding agent

You can write a change with a coding agent, but you are still its author. Read every line, run it, and be ready to explain it in review. Sign the commits off yourself and leave out co-author and tool trailers. We close a pull request whose author can't explain it.

## Sign your commits

scry uses the [Developer Certificate of Origin](https://developercertificate.org). By signing off a commit you state that you wrote the change or have the right to submit it under the project's license, [Apache 2.0](LICENSE). Add the sign-off with `-s`:

```bash
git commit -s
```
