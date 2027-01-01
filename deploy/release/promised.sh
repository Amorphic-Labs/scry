#!/usr/bin/env bash
# Checks what scry promises to settings and scripts that rely on it, which tests write into
# crates/cli/promised/ from the code, against the newest release. A line of that release's file may go
# only with a new minor version. The promises start with the first release that holds the files.
set -euo pipefail
cd "$(dirname "$0")/../.."
export LC_ALL=C # comm and sort have to agree on the order
minor() { cut -d. -f1,2 <<<"${1#v}"; }

tags="$(git -c versionsort.suffix=- ls-remote --tags --refs --sort=-version:refname origin 'v*')"
tag="$(head -1 <<<"$tags" | sed 's#.*refs/tags/##')"
[ -n "$tag" ] || { echo "nothing is released yet"; exit; }
version="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml)"
# A shallow checkout, as CI's is, stays one, and a whole one stays whole.
depth=(); if [ "$(git rev-parse --is-shallow-repository)" = true ]; then depth=(--depth 1); fi
git fetch -q --no-tags "${depth[@]}" origin "refs/tags/$tag"
files="$(git ls-tree -r --name-only FETCH_HEAD crates/cli/promised/)"
[ -n "$files" ] || { echo "$tag promises nothing yet"; exit; }
while read -r file; do
    before="$(git show "FETCH_HEAD:$file")"
    gone="$(comm -23 <(sort <<<"$before") <(if [ -e "$file" ]; then sort "$file"; fi))"
    if [ -n "$gone" ] && [ "$(minor "$tag")" = "$(minor "$version")" ]; then
        echo "$tag promised these in $file, and $version takes them away:"
        echo "$gone"
        echo "keep them, or raise the minor version in Cargo.toml and say so in the release notes"
        exit 1
    fi
done <<<"$files"
