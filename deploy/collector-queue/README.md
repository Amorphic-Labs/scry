# Removing a poison request from the collector's queue

A poison request is one that ClickHouse rejects every time it is sent: a row it can't convert, a column that no longer exists, or records spread over more partitions than one insert may touch. The collector retries every failed request without limit and never drops one, so a poison request holds one of its signal's 2 export consumers for good. Two of them stop that signal's exports, and once its queue fills, the collector refuses new records of that signal. `scry status` points here when the "Collector queue filling" alert fires.

This runbook finds the poison request and removes it from the queue with `queuetool`, the small Go program in this folder. Removing it loses the records it holds from raw: the agent moved its read cursors past them once the collector acknowledged the request, so it never sends them again. Fix the cause instead whenever you can (step 1). The request then lands on its next retry and nothing is lost.

Run the commands from the root of a scry checkout, as the person who runs scry. The steps use the install's queue volume, `scry_collector-queue`. A worktree's volume is `scry-wt-<site>_collector-queue`, and its `scry down` and `scry up` run in that worktree.

`queuetool` runs in a one-off `golang:1.26` container, so the first run pulls that image (about 1.3 GB) and downloads the modules `go.sum` pins, which needs network access. Its `go.mod` pins it to the queue file format of the collector `deploy/compose.yaml` runs (bbolt, queue metadata key `qmv0`), and a scry-cli test fails when the two name different collector versions: a collector upgrade re-pins `go.mod` and re-checks the format against the collector's source.

## 1. Confirm it is a poison request

```bash
scry logs collector | grep 'Will retry'
```

A poison request shows as the same `error` repeating for one `otelcol.signal` while `scry status` reports ClickHouse healthy. The line names the signal and ClickHouse's error, never the request. Note both.

If the error names something you can fix, fix it and stop here: re-add a dropped column, or raise the setting the insert exceeds, such as `max_partitions_per_insert_block` (`crates/cli/src/files.rs`).

## 2. Stop scry

```bash
scry down
```

`scry down` stops the collector and the agent and keeps the queue volume. A `scry up` that the systemd service supervises ends with exit 0 when `scry down` runs, and systemd leaves it stopped. The collector logs `Exporting failed. Dropping data.` as it stops, but its queue keeps every request.

Stop scry while the retry line from step 1 is still repeating: the poison request is then one of the at most 2 requests the queue lists as in flight (its "dispatched" list).

## 3. Back up the queue

The backup and the removed request hold captured records, so they go in the install's state folder, never into the checkout, where git would offer to commit them:

```bash
mkdir -p "${XDG_STATE_HOME:-$HOME/.local/state}/scry/collector-queue"
docker run --rm -v scry_collector-queue:/q:ro \
  -v "${XDG_STATE_HOME:-$HOME/.local/state}/scry/collector-queue":/out busybox \
  tar -C /q -cf "/out/collector-queue-$(date -u +%Y%m%dT%H%M%SZ).tar" .
```

To undo the removal, extract this archive from that folder back into the volume while scry is down.

## 4. Find the request

Each signal has its own queue file in the volume: `exporter_clickhouse__logs`, `exporter_clickhouse__traces` or `exporter_clickhouse__metrics`. Pick the one for the signal from step 1, and list its requests:

```bash
docker run --rm -v scry_collector-queue:/q -v "$PWD/deploy/collector-queue":/src -w /src \
  golang:1.26 go run . show /q/exporter_clickhouse__logs
```

`show` prints the queue's read and write indexes, the dispatched list, then each request's index, size and state (`queued` or `dispatched`). Print each dispatched request as OTLP JSON:

```bash
docker run --rm -v scry_collector-queue:/q -v "$PWD/deploy/collector-queue":/src -w /src \
  golang:1.26 go run . dump /q/exporter_clickhouse__logs 1234
```

Match each one against the error. Code 252 (too many partitions) means records on many days; `No such column` names a table; a conversion error names an attribute. If neither request clearly matches, run `scry up`, wait for the retry line, run `scry down` and look again: the request dispatched both times is the poison. The collector gives each in-flight request a new index on every start, so compare the dumps, not the indexes.

Both commands open the file read-only, and they fail with `queuetool: timeout` while a collector holds it.

## 5. Remove it

```bash
docker run --rm -v scry_collector-queue:/q \
  -v "${XDG_STATE_HOME:-$HOME/.local/state}/scry/collector-queue":/out \
  -v "$PWD/deploy/collector-queue":/src -w /src \
  golang:1.26 go run . remove /q/exporter_clickhouse__logs 1234 /out/poison-logs-1234.bin
```

`remove` writes the request's exact bytes to the `.bin` file in the state folder's `collector-queue`, then deletes the request and drops it from the dispatched list in one transaction, as the collector does once a request is delivered. It refuses a request that isn't dispatched, so it never removes one the collector hasn't yet tried. The `.bin` file belongs to root, since the container runs as root.

The request's records are now gone from raw. The `scry.stream` and `scry.offset` attributes in its dump name the source lines they came from.

## 6. Check it is gone

Run `show` again: the index is in neither the requests nor the dispatched list. Then start scry:

```bash
scry up
```

The collector logs `Loaded queue metadata` with one dispatched item fewer, then `Moved items for dispatching back to queue`, and no more `Will retry` lines with that error. The "Collector queue filling" alert resolves once the queue drains.
