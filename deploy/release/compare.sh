#!/usr/bin/env bash
# compare.sh <builds> <release>: gathers the files to release, with their SHA256SUMS, into the folder
# <release>. They are the ones GitHub's runners built (<builds>/<architecture>-github), and each has
# to be the same, byte for byte, as what another company's runner made of the same commit
# (<builds>/<architecture>-blacksmith), so neither can slip anything in alone. Any job of a run can
# replace another's artifact, but not its outputs, so BUILT holds the builds' hashes as each job put
# them out, and `files` hands the release's on the same way.
set -euo pipefail
export LC_ALL=C # so that files sort alike everywhere
[ "$(cd "$1" && sha256sum -- */* | sort)" = "$(sort <<<"$BUILT")" ] || { echo "::error::the artifacts of this run aren't the files its jobs built"; exit 1; }
differ=0
mkdir -p "$2"
for build in "$1"/*-github; do
    for file in "$build"/*; do
        name="$(basename "$file")"
        other="${build%-github}-blacksmith/$name"
        if ! cmp "$file" "$other"; then
            differ=1
            case "$name" in
                *.tar.gz)
                    for archive in "$file" "$other"; do
                        echo "$archive holds:"
                        # shellcheck disable=SC2016 # tar sets the variable and runs the command.
                        tar -xzf "$archive" --to-command='echo "$(sha256sum | cut -c1-64)  $TAR_FILENAME"'
                    done
                    ;;
            esac
        # Each architecture's build makes the same component list.
        elif [ -e "$2/$name" ]; then
            cmp "$file" "$2/$name" || differ=1
        else
            cp "$file" "$2/"
        fi
    done
done
[ "$differ" = 0 ] || { echo "::error::two builds of $GITHUB_SHA differ, so at least one isn't what the source says"; exit 1; }
cd "$2"
sha256sum -- * >SHA256SUMS.tmp
mv SHA256SUMS.tmp SHA256SUMS
{ echo "files<<END"; sha256sum -- *; echo END; } | tee -a "$GITHUB_OUTPUT"
