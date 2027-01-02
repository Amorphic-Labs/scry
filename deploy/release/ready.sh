#!/usr/bin/env bash
# Says what keeps the checked-out commit from being released, and hands the version to the jobs after
# it. A release (PUBLISH=true) stops here if anything does; a dry run only reports it.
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
python3 deploy/release/first_attempts.py || problem "cannot verify 49 first-attempt passes in the last 50 completed main CI runs"

# A passing rerun leaves the failure visible until its issue is resolved.
if ! unsteady="$(gh api "repos/$GITHUB_REPOSITORY/issues?state=open&per_page=100" --paginate \
    --jq '.[] | select(.pull_request == null and (.title | startswith("Unsteady test: "))) | .number')"; then
    problem "cannot check open unsteady test issues: check GitHub access and issues: read permission"
elif [ -n "$unsteady" ]; then
    problem "open unsteady test issues: $(paste -sd, <<<"$unsteady"). Close each issue once its fix is merged, then run Release again"
fi

version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)"
taken="$(gh release list --limit 1000 --json tagName --jq '.[].tagName')
$(gh api "repos/$GITHUB_REPOSITORY/git/matching-refs/tags/v$version" --jq '.[].ref | ltrimstr("refs/tags/")')"
if grep -qxF "v$version" <<<"$taken"; then
    problem "v$version already has a release, a draft or a tag: raise the version in Cargo.toml, or delete the draft"
fi
grep -qF "/scry/v$version/llms-install.md" README.md ||
    problem "README.md's prompt for an agent names another release's instructions: point it at v$version"

# GitHub makes an environment nobody set up on first use, with nothing guarding it, so a release
# looks at the guards first: a person's approval, main alone, and no way around for an administrator.
# GitHub lists the branches on a page of their own.
guards="repos/$GITHUB_REPOSITORY/environments/release"
{ gh api "$guards" && gh api "$guards/deployment-branch-policies"; } 2>/dev/null |
    jq -se '(.[0].protection_rules // [] | any(.type == "required_reviewers"))
        and .[0].can_admins_bypass == false
        and ([.[1].branch_policies[]? | [.type, .name]] == [["branch", "main"]])' >/dev/null ||
    problem "the GitHub environment release has to need a maintainer's approval, accept main alone and let no administrator past: set it up as deploy/release/RUNBOOK.md says"

echo "version=$version" >>"$GITHUB_OUTPUT"
[ "$found" = 0 ] || [ "$PUBLISH" != true ]
