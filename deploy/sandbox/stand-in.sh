# shellcheck shell=bash
# The harness stand-ins' shared parts, sourced by bin/claude and bin/codex: writing a fixture's
# files as a harness appends to them, and running a hook event's command handlers as a harness
# does. run_hooks prints `hook <event> <exit code> <milliseconds>` on stderr for each handler,
# the line sandbox.sh's hooks-within step reads.

# Copies `from`'s tree into `to` a line at a time, as a harness appends to its files while a
# session runs.
copy_line_by_line() {
    local from="$1" to="$2" path line
    while IFS= read -r path; do
        if [ -d "$from/$path" ]; then mkdir -p "$to/$path"; continue; fi
        : > "$to/$path"
        while IFS= read -r line; do
            printf '%s\n' "$line" >> "$to/$path"
            sleep 0.02
        done < "$from/$path"
        # A last line without a newline.
        [ -z "$line" ] || printf '%s' "$line" >> "$to/$path"
    done < <(cd "$from" && find . -mindepth 1 | sort)
}

# Runs `event`'s handlers, read from stdin as `<timeout seconds> <command>` lines, each with
# `payload` on its stdin and under its timeout.
run_hooks() {
    local event="$1" payload="$2" timeout command start code
    while read -r timeout command; do
        start="$(date +%s%N)"
        code=0
        timeout "$timeout" bash -c "$command" <<< "$payload" || code=$?
        echo "hook $event $code $(( ($(date +%s%N) - start) / 1000000 ))" >&2
    done
}
