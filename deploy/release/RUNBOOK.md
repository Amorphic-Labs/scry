# How to release scry

For maintainers: how to publish a release, finish one that failed halfway, take a bad one back and keep the dependencies current. The [Release workflow](../../.github/workflows/release.yml) does the work, and nothing is published until you approve it.

## Publish a release

1. Open a pull request that raises `version` in `Cargo.toml` and points the agent's prompt in `README.md` at the new tag, `/scry/v<version>/llms-install.md`. Merge it and wait until CI passes on `main`. If CI says that the version takes away something the last release promised, keep it or raise the minor version.
2. Open **Actions > Release > Run workflow** on `main` and start it with nothing ticked. This dry run builds everything and publishes nothing. Its summary lists the files it would publish, and the `ready` job warns about anything that would stop a release.
3. Start it again with **publish** ticked. The workflow builds each archive twice, on GitHub's runners and on Blacksmith's, and stops if they differ by a byte.
4. Approve the run under **Review deployments**. You can do so at once: the signing starts 24 hours after the builds end, whenever you approved. Until the release is out, merge nothing that changes `.github/workflows/`, such as Dependabot's weekly pull request, because GitHub then refuses to let the workflow publish. To call the release off, cancel the run.
5. Read the notes GitHub wrote for the published release, and edit them so that they open with what people will notice.

Each Tuesday the workflow starts a dry run by itself, so a broken release build shows up before you need it.

## Publish a fix that can't wait

Only a wrong total, or leaked or lost records, may skip the day. Follow the steps above, and write why into **expedited** when you tick **publish**. Every check still runs, but the signing waits one hour. The notes give your reason, and the workflow opens an issue that asks for a review afterwards. Cancel a release that is still waiting first, because only one can run at a time.

## Finish a release that failed halfway

Open the failed run and choose **Re-run failed jobs**. If signing had succeeded, only `publish` runs again, without another wait. It uploads the files that are missing and replaces none.

If it says that a draft is in the way or holds other files, delete that draft and re-run the job. A draft has no tag, so the version stays free.

If it says that `main`'s workflow files have changed, publish the signed files yourself, from a checkout of this repository. The script checks every signature first, as it does in the workflow, and needs no new wait:

```bash
run=12345678901 version=0.0.0   # the failed run's number, and the version without the v
expedited=""                    # the reason, if the release was expedited
gh auth refresh --scopes workflow
gh run download "$run" --name release --dir "target/v$version"
VERSION="$version" EXPEDITED="$expedited" GITHUB_SHA="$(gh run view "$run" --json headSha --jq .headSha)" \
  deploy/release/publish.sh "target/v$version"
```

## Take a bad release back

GitHub locks a published release's tag and files, so you can't replace it. Point the download links at the release before it, and mark the bad one.

```bash
bad=v0.0.0 good=v0.0.0   # the release to withdraw, and the one before it
gh release edit "$good" --latest
gh release edit "$bad" --prerelease --notes "**Withdrawn.** Install $good instead. $(gh release view "$bad" --json body --jq .body)"
curl -sI https://github.com/Amorphic-Labs/scry/releases/latest | grep -i '^location:'
```

The last line has to name the good release. Then say in the notes what goes wrong and how to go back, and publish the fix as a new version. If the release puts people at risk, also publish a security advisory. Delete a release only when its files must not be downloaded again, since its version can never be used again.

## Keep the dependencies current

Every Monday Dependabot opens one pull request with the updates that are at least a week old. CI's `rust` job fails when a new version of a crate isn't audited. On that branch, run:

```bash
cargo vet regenerate exemptions   # a crate already on the list moves to its new version
just crate-audits                 # names a crate that is new to the list
```

For a crate that is new to the list, read it with `cargo vet inspect`, then record it with `cargo vet certify`. Commit `supply-chain/` to the branch.

A fix for a known vulnerability comes in a pull request of its own as soon as it's published. While the fixed version is less than a week old, CI fails until you list it as `name@version`, with the advisory it closes, in `young_crates` in the `justfile` or under `minimumReleaseAgeExclude` in `web/pnpm-workspace.yaml`.

Dependabot doesn't update these, so look at them once a month:

- **The tools in `.config/mise.toml`.** Run `mise outdated --bump`, change the versions, then run `mise lock`.
- **mise itself.** Change `version` and both hashes in `.github/actions/setup/action.yml`.
- **Rust.** Change `channel` in `rust-toolchain.toml` and fix what its new lints find.
- **The container images in `deploy/`.** Run the install rehearsal (`just install-rehearsal`) with a new database version before you merge it.

An advisory without a fix can be ignored for up to 90 days. Add it to `deny.toml` with `expiry` and `reason`, or to `audit.ignore` in `web/pnpm-workspace.yaml` with a comment such as `# until 2027-03-31: the app never parses untrusted YAML`.

## Set up the repository once

In **Settings > Advanced Security**, turn on **Dependabot security updates**. Without them, a fix for a known vulnerability waits for the weekly pull request.

A release refuses to start until two environments exist. In **Settings > Environments**, create `release` and `release-expedited`, each with:

1. **Required reviewers**: you. Leave **Prevent self-review** off, because scry has one maintainer.
2. **Wait timer**: 1440 minutes for `release`, 60 for `release-expedited`.
3. **Allow administrators to bypass configured protection rules**: off.
4. **Deployment branches and tags**: **Selected branches and tags**, with `main` as the only one.
