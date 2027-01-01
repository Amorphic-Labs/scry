#!/usr/bin/env bash
# publish.sh <folder>: publishes the signed files in <folder> as v$VERSION. Run again after a
# failure it goes on where the last run stopped: it uploads what is missing and replaces nothing.
# With a reason in EXPEDITED, the release notes give it, and an issue asks for the review that the
# shorter wait left no time for.
set -euo pipefail
folder="$1" tag="v$VERSION"
(cd "$folder" && sha256sum --quiet -c SHA256SUMS)
"$(dirname "$0")/verify.sh" "$folder"/*

built="$(cd "$folder" && sha256sum -- * | sed 's/^\([0-9a-f]*\)  /sha256:\1 /' | sort)"
uploaded() { gh release view "$tag" --json assets --jq '.assets[] | "\(.digest) \(.name)"' | sort; }

state="$(gh release list --limit 1000 --json tagName,isDraft --jq ".[] | select(.tagName == \"$tag\") | .isDraft")"
# GitHub lets no workflow's own token tag a commit whose workflow files aren't main's any more.
workflows() { gh api "repos/$GITHUB_REPOSITORY/contents/.github?ref=$1" --jq '.[] | select(.name == "workflows") | .sha'; }
if [ "$state" != false ] && [ -n "${GITHUB_ACTIONS:-}" ] && [ "$(workflows "$GITHUB_SHA")" != "$(workflows main)" ]; then
    echo "::error::main's workflow files have changed since $GITHUB_SHA, so GitHub won't let this job publish it: publish the signed files yourself, as deploy/release/RUNBOOK.md says"
    exit 1
fi
if [ -z "$state" ]; then
    notes=""
    if [ -n "$EXPEDITED" ]; then
        notes="**Expedited:** this release waited one hour instead of a day, because $EXPEDITED. Every check still ran."
    fi
    gh release create "$tag" --draft --target "$GITHUB_SHA" --title "$tag" --notes "$notes" --generate-notes
fi
if [ "$state" != false ]; then
    commit="$(gh release view "$tag" --json targetCommitish --jq .targetCommitish)"
    [ "$commit" = "$GITHUB_SHA" ] || { echo "::error::a draft of $tag for another commit, $commit, is in the way: delete it and rerun this job"; exit 1; }
    comm -23 <(echo "$built") <(uploaded) | while read -r _ name; do gh release upload "$tag" "$folder/$name" </dev/null; done
fi
[ "$(uploaded)" = "$built" ] || { echo "::error::$tag holds other files than this run built: if it is a draft, delete it and rerun this job"; exit 1; }
if [ "$state" != false ]; then gh release edit "$tag" --draft=false --latest; fi

if [ -n "$EXPEDITED" ]; then
    title="Review the expedited release $tag"
    asked="$(gh issue list --state all --limit 1000 --json title --jq '.[].title')"
    grep -qxF "$title" <<<"$asked" ||
        gh issue create --title "$title" --body "$tag was published after one hour instead of a day, because $EXPEDITED.

Read what changed since the release before it, and say here whether anything should have waited."
fi
