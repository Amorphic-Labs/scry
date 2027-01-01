#!/usr/bin/env bash
# Preloading libfaketime into the scheduler or the CLI's jemalloc can deadlock at startup.
# Agent tests compare file ages with kernel timestamps, which libfaketime cannot shift.
set -eu
if [[ "${CARGO_PKG_NAME:-}" != scry-cli && "${CARGO_PKG_NAME:-}" != scry-agent && "$*" != *--list* ]]; then
    export LD_PRELOAD="$TEST_CLOCK"
fi
exec "$@"
