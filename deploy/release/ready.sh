#!/usr/bin/env bash
# Says what keeps the checked-out commit from being released, and hands the version, and the GitHub
# environment that guards it, to the jobs after it. A release (PUBLISH=true) stops here if anything
# does; a dry run only reports it.
set -euo pipefail
cd "$(dirname "$0")/../.."

level=warning
if [ "$PUBLISH" = true ]; then level=error; fi
found=0
problem() {
    found=1
    echo "::$level::$1"
}

[ "$GITHUB_REF" = refs/heads/main ] || problem "a release comes from main, not $GITHUB_REF"
ci="$(gh run list --workflow ci.yml --branch main --event push --commit "$GITHUB_SHA" --json conclusion --jq '.[0].conclusion')"
[ "$ci" = success ] || problem "CI hasn't passed on main for $GITHUB_SHA (${ci:-not finished}): run this again once it has"

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)"
taken="$(gh release list --limit 1000 --json tagName --jq '.[].tagName')
$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/v$version" --jq '.[].ref | ltrimstr("refs/tags/")')"
if grep -qxF "v$version" <<<"$taken"; then
    problem "v$version already has a release, a draft or a tag: raise the version in Cargo.toml, or delete the draft"
fi
grep -qF "/scry/v$version/llms-install.md" README.md ||
    problem "README.md's prompt for an agent names another release's instructions: point it at v$version"

# GitHub makes an environment nobody set up on first use, with nothing guarding it, so a release
# looks at the guards first: a wait, a person's approval, main alone, and no way around for an
# administrator. GitHub lists the branches on a page of their own.
environment=release wait=1440
if [ -n "$EXPEDITED" ]; then environment=release-expedited wait=60; fi
guards="repos/$GITHUB_REPOSITORY/environments/$environment"
{ gh api "$guards" && gh api "$guards/deployment-branch-policies"; } 2>/dev/null |
    jq -se --argjson wait "$wait" '(.[0].protection_rules // []) as $rules
        | ($rules | any(.type == "wait_timer" and .wait_timer >= $wait))
        and ($rules | any(.type == "required_reviewers"))
        and .[0].can_admins_bypass == false
        and ([.[1].branch_policies[]? | [.type, .name]] == [["branch", "main"]])' >/dev/null ||
    problem "the GitHub environment $environment has to wait $wait minutes, need a maintainer's approval, accept main alone and let no administrator past: set it up as deploy/release/RUNBOOK.md says"

{
    echo "version=$version"
    echo "environment=$environment"
    echo "wait=$wait"
} >>"$GITHUB_OUTPUT"
[ "$found" = 0 ] || [ "$PUBLISH" != true ]
