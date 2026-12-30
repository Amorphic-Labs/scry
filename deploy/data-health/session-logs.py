"""Read held-offsets.sql rows and measure session log capture and harness use."""

import json
import os
import re
import subprocess
import sys
from datetime import datetime
from fnmatch import fnmatchcase
from hashlib import sha256
from pathlib import Path
from stat import S_ISDIR, S_ISREG
from tempfile import TemporaryDirectory

# Match the collector's record limit, independent of the decompression buffer.
RECORD_BYTES_MAX = 8 * 1024 * 1024
CHUNK_BYTES = 65536
SCANNER_HASH = sha256(Path(__file__).read_bytes())


def read_gaps(path):
    try:
        with path.open("rb") as cache:
            return dict(line.decode().split() for line in cache if re.fullmatch(rb"[0-9a-f]{64} [0-9a-f]{64}\n", line))
    except OSError:
        return {}


def save_gaps(path, gaps):
    # Keep just the last scan. An unavailable cache only costs another scan.
    try:
        path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with TemporaryDirectory(dir=path.parent) as scratch:
            cache = Path(scratch) / path.name
            cache.write_text("".join(f"{key} {digest}\n" for key, digest in gaps.items()))
            cache.replace(path)
    except OSError:
        pass


def read_log(path, size_bytes, offset, should_check_window, should_measure_capture, start, end, harness, fragments, hint):
    # Raw holds the line starting at offset. Count through its newline, in decompressed bytes.
    is_outside_window = False
    if path.suffix != ".zst":
        if offset is None and not should_check_window:
            return size_bytes, 0, False
        with path.open("rb") as log:
            if should_check_window and harness == "codex":
                is_outside_window = is_rollout_outside_window(log, size_bytes, start, end, fragments, hint)
            elif should_check_window:
                _, is_outside_window = read_start(log, end, harness)
                if harness == "claude-code" and not is_outside_window:
                    log.seek(0)
                    is_outside_window = is_transcript_outside_window(log, start, end)
            if offset is None:
                return size_bytes, 0, is_outside_window
            log.seek(offset)
            while part := log.readline(CHUNK_BYTES):
                if part.endswith(b"\n"):
                    break
            return size_bytes, min(size_bytes, log.tell()), is_outside_window

    size_bytes = held_bytes = 0
    with path.open("rb") as archive, subprocess.Popen(
        ["zstd", "-dcq"], stdin=archive, stdout=subprocess.PIPE
    ) as reader:
        if should_check_window:
            part, is_outside_window = read_start(reader.stdout, end, harness)
        else:
            part = reader.stdout.read(CHUNK_BYTES)
        # A recent archive may still be growing. Stop once we have the header.
        if not should_measure_capture and (part.endswith(b"\n") or len(part) > RECORD_BYTES_MAX):
            reader.kill()
            return 0, 0, is_outside_window
        # Capture needs the full decompressed size and every frame's checksum.
        while part:
            if offset is not None and not held_bytes:
                newline = part.find(b"\n", max(0, offset - size_bytes))
                if newline >= 0:
                    held_bytes = size_bytes + newline + 1
            size_bytes += len(part)
            part = reader.stdout.read(CHUNK_BYTES)
    if reader.returncode:
        raise subprocess.CalledProcessError(reader.returncode, reader.args)
    return size_bytes, (held_bytes or size_bytes) if offset is not None else 0, is_outside_window


def read_start(log, end, harness):
    # Keep the bytes we consumed for capture: the decompression pipe cannot seek.
    # An extra byte distinguishes a complete record from a valid JSON prefix.
    if harness in ("codex", "antigravity", "grok-build"):
        line = log.readline(RECORD_BYTES_MAX + 1)
        return line, started_after_window(line, end, harness)
    # Claude Code can write metadata before its first conversation record. A resumed
    # transcript or an unfamiliar prefix is not proof that the session started late.
    prefix = bytearray()
    while len(prefix) < RECORD_BYTES_MAX:
        line = log.readline(RECORD_BYTES_MAX - len(prefix) + 1)
        prefix.extend(line)
        if not line.endswith(b"\n") or len(prefix) > RECORD_BYTES_MAX:
            break
        try:
            record = json.loads(line)
        except (ValueError, RecursionError):
            break
        if not isinstance(record, dict):
            break
        kind = record.get("type")
        if kind in ("custom-title", "session-owner", "api-request-route", "mode", "atis-latch"):
            if "timestamp" in record and not dated_after_window(record, end):
                break
            continue
        if not dated_after_window(record, end):
            break
        if kind == "queue-operation":
            continue
        return prefix, kind in ("user", "attachment") and record.get("parentUuid", "") is None
    return prefix, False


def is_transcript_outside_window(log, start, end):
    # A headless fork writes its own late record before the older ones it copies, so order proves nothing.
    # Undated metadata can't be placed in time: a process that only exited in the window isn't counted.
    has_earlier_record = False
    while line := log.readline(RECORD_BYTES_MAX + 1):
        when, record = strict_record(line, False)
        if record is None:
            return False
        if "timestamp" not in record:
            continue
        if when is None or start <= when < end:
            return False
        has_earlier_record |= when < start
    return has_earlier_record


def started_after_window(line, end, harness):
    # An append after the cutoff can belong to an older session.
    if harness == "codex":
        when, _ = strict_record(line, True)
        return when is not None and when >= end
    if len(line) > RECORD_BYTES_MAX and not line.endswith(b"\n"):
        return False
    try:
        header = json.loads(line)
    except (ValueError, RecursionError):
        return False
    if not isinstance(header, dict):
        return False
    if harness == "antigravity":
        index = header.get("step_index")
        return (
            header.get("type") == "USER_INPUT" and type(index) is int and index == 0
            and dated_after_window(header, end, "created_at")
        )
    return line.endswith(b"\n") and first_prompt_after_window(header, end)


def first_prompt_after_window(header, end):
    # A later prompt, even the first one on disk, may resume an older session.
    params = header.get("params")
    if header.get("method") != "session/update" or not isinstance(params, dict):
        return False
    session = params.get("sessionId")
    if not isinstance(session, str) or not session.strip():
        return False
    update = params.get("update")
    if not isinstance(update, dict) or update.get("sessionUpdate") != "user_message_chunk":
        return False
    prompt = update.get("_meta")
    index = prompt.get("promptIndex") if isinstance(prompt, dict) else None
    if type(index) is not int or index != 0:
        return False

    # If both clocks are present they must agree on the side of the cutoff.
    meta = params.get("_meta")
    times = []
    if "timestamp" in header:
        times.append((header["timestamp"], end))
    if isinstance(meta, dict) and "agentTimestampMs" in meta:
        times.append((meta["agentTimestampMs"], end * 1000))
    return bool(times) and all(
        type(at) in (int, float) and cutoff <= at < float("inf") for at, cutoff in times
    )


def unique_fields(pairs):
    fields = dict(pairs)
    if len(fields) != len(pairs):
        raise ValueError("ambiguous fields")
    return fields


def reject_nonfinite(value):
    raise ValueError("nonfinite number")


def strict_record(line, is_first):
    if len(line) > RECORD_BYTES_MAX and not line.endswith(b"\n"):
        return None, None
    try:
        record = json.loads(line, object_pairs_hook=unique_fields, parse_constant=reject_nonfinite)
    except (ValueError, RecursionError):
        return None, None
    if not isinstance(record, dict) or (is_first and record.get("type") != "session_meta"):
        return None, None
    return strict_time(record), record


def strict_time(record):
    # fromisoformat normalizes out-of-range offset minutes into hours.
    timestamp = record.get("timestamp")
    if not isinstance(timestamp, str) or not re.fullmatch(
        r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.\d+)?(?:Z|[+-]\d\d:[0-5]\d)", timestamp
    ):
        return None
    return record_time(record)


def numbered_retry(line, start):
    # A retry can restamp the same ordinal. Compare everything except the
    # leading timestamp, and only if it also predates the window.
    stamp = re.match(rb'^\{"timestamp":"([0-9T:.-]+Z)","ordinal":[0-9]+,', line)
    if not stamp:
        return None
    when = strict_time({"timestamp": stamp[1].decode("ascii")})
    if when is None or when >= start:
        return None
    return line[stamp.end(1):]


def add_retry_prefix(prefixes, fragment, start):
    # A partial type can match both task_started and task_complete.
    if not fragment or b"task_started" in fragment:
        return False
    partial = re.search(rb'"type"\s*:\s*"([^"]*)$', fragment)
    if partial and b"task_started".startswith(partial[1]):
        return False

    # Keep the longest compatible prefix of each kind. A line cut before
    # its record number must match the retry byte for byte.
    numbered = numbered_retry(fragment, start)
    key = "numbered" if numbered else "literal"
    prefix = numbered or fragment
    previous = prefixes.get(key, b"")
    if prefix.startswith(previous):
        prefixes[key] = prefix
        return True
    return previous.startswith(prefix)


def matches_retry(prefixes, line, record, start, open_turns):
    if not line.startswith(prefixes.get("literal", b"")):
        return False
    if "numbered" in prefixes:
        retry = numbered_retry(line, start)
        if not retry or not retry.startswith(prefixes["numbered"]):
            return False
    # Even a response item can name an earlier, already closed turn.
    for fields in (record, record.get("payload")):
        if not isinstance(fields, dict) or "turn_id" not in fields:
            continue
        turn = fields["turn_id"]
        if not isinstance(turn, str) or turn not in open_turns:
            return False
    return True


def clocks_agree(event, when, start, end):
    # A completion can describe earlier work. Each supplied clock must be
    # on the same side of the window as the record itself.
    for clock, scale in (
        ("started_at", 1), ("completed_at", 1), ("started_at_ms", 1000), ("completed_at_ms", 1000)
    ):
        if clock not in event:
            continue
        ticks = event[clock]
        if type(ticks) is not int or not (
            ticks < start * scale and when < start or ticks >= end * scale and when >= end
        ):
            return False
    return True


class RolloutTurns:
    # A permission wait can span a silent day. Require each older turn to
    # close before the window and a distinct turn to start after it.
    def __init__(self, start, end):
        self.start = start
        self.end = end
        self.open = set()
        self.closed = set()
        self.resumed = set()

    def has_gap(self):
        return bool(self.closed and self.resumed) and not self.open

    def try_apply(self, record, when, is_retry):
        if self.start <= when < self.end:
            return False
        if record.get("type") not in ("event_msg", "turn_context"):
            return True
        event = record.get("payload")
        if not isinstance(event, dict):
            return False
        kind = event.get("type")
        turn = event.get("turn_id")
        # Codex records history injected outside a turn under an id of its own, which nothing closes.
        if record["type"] == "turn_context" and isinstance(turn, str) and re.fullmatch(r"auto-compact-\d+", turn):
            return True

        # Only a start can introduce a new turn after the cutoff. A late
        # context or completion may still belong to work before the gap.
        if record["type"] == "turn_context" or (kind != "task_started" and turn is not None):
            if not isinstance(turn, str):
                return False
            if when < self.start and turn not in self.open and turn not in self.closed:
                # A fork can start partway through a turn it copied, whose first record then opens it.
                self.open.add(turn)
            if when >= self.end and turn not in self.resumed:
                return False
        if record["type"] == "turn_context":
            return True
        if not isinstance(kind, str) or not kind or not clocks_agree(event, when, self.start, self.end):
            return False

        if kind not in ("task_started", "task_complete", "turn_aborted"):
            return True
        if not isinstance(turn, str) or not turn.strip() or turn in self.closed:
            return False
        if when >= self.end:
            if self.open:
                return False
            self.resumed.add(turn)
        elif self.resumed:
            return False
        elif kind == "task_started":
            if is_retry or turn in self.open:
                return False
            self.open.add(turn)
        elif turn in self.open:
            self.open.remove(turn)
            self.closed.add(turn)
        else:
            return False
        return True


def scan_rollout(log, size_bytes, start, end, fragments, digest):
    turns = RolloutTurns(start, end)
    prefixes = {}
    while log.tell() < size_bytes:
        offset = log.tell()
        line = log.readline(min(RECORD_BYTES_MAX + 1, size_bytes - offset))
        digest.update(line)
        when, record = strict_record(line, False)
        if not line.endswith(b"\n"):
            return False

        # A fragment has one possible owner only inside a single open turn.
        # Require every fragment to match the very next complete record.
        if when is None:
            if len(turns.open) != 1 or not fragments:
                return False
            fragment = line[:-1]
            if (offset, sha256(fragment).hexdigest()) not in fragments:
                return False
            if not add_retry_prefix(prefixes, fragment, start):
                return False
            continue
        is_retry = bool(prefixes)
        if is_retry:
            if when >= start or not matches_retry(prefixes, line, record, start, turns.open):
                return False
            prefixes.clear()

        if not turns.try_apply(record, when, is_retry):
            return False
    return turns.has_gap()


def is_rollout_outside_window(log, size_bytes, start, end, fragments, hint):
    header = log.readline(min(RECORD_BYTES_MAX + 1, size_bytes))
    opened, _ = strict_record(header, True)
    if opened is None or opened >= start:
        return opened is not None and opened >= end
    if not header.endswith(b"\n"):
        return False

    # Try a line captured during the window before scanning an old session.
    # The offset is only a hint. Confirm the line and its timestamp on disk.
    if len(header) <= hint < size_bytes:
        log.seek(hint - 1)
        if log.read(1) == b"\n":
            line = log.readline(min(RECORD_BYTES_MAX + 1, size_bytes - hint))
            when, _ = strict_record(line, False)
            if when is not None and start <= when < end:
                return False
        log.seek(len(header))

    # Never infer a gap from sorted timestamps or file metadata. A repeat
    # scan can hash the same bytes in chunks instead of decoding every line.
    digest = SCANNER_HASH.copy()
    digest.update(json.dumps([start, end, size_bytes, sorted(fragments or ())]).encode())
    digest.update(header)
    key = digest.hexdigest()
    if key in previous_gaps:
        check = digest.copy()
        while log.tell() < size_bytes:
            part = log.read(min(CHUNK_BYTES, size_bytes - log.tell()))
            if not part:
                return False
            check.update(part)
        if check.hexdigest() == previous_gaps[key]:
            if log.read(1):
                return False
            current_gaps[key] = check.hexdigest()
            return True
        log.seek(len(header))

    # An append after listing can contain earlier events. Keep growing
    # rollouts in the count without chasing the writer.
    if not scan_rollout(log, size_bytes, start, end, fragments, digest) or log.read(1):
        return False
    current_gaps[key] = digest.hexdigest()
    return True


def record_time(record, field="timestamp"):
    try:
        timestamp = record.get(field)
        if not isinstance(timestamp, str):
            return None
        when = datetime.fromisoformat(timestamp.replace("Z", "+00:00"))
        return when.timestamp() if when.tzinfo is not None else None
    except ValueError:
        return None


def dated_after_window(header, end, field="timestamp"):
    when = record_time(header, field)
    return when is not None and when >= end


def scan_logs(root, pattern):
    # glob suppresses directory read errors, making an active harness look idle.
    name, _, rest = pattern.partition("/")
    if rest and "*" not in name:
        # The harness may never have created this directory. A broken link
        # still has a directory entry and must fail when scanned.
        try:
            (root / name).lstat()
        except FileNotFoundError:
            return
        yield from scan_logs(root / name, rest)
        return
    with os.scandir(root) as entries:
        for entry in entries:
            if entry.name.startswith(".") or not fnmatchcase(entry.name, name):
                continue
            if not rest:
                yield Path(entry.path)
            # is_dir() hides a dangling link to a directory full of logs.
            elif S_ISDIR(entry.stat().st_mode):
                yield from scan_logs(Path(entry.path), rest)


def scan_session_files(harness, stream, root, patterns):
    logs = {}
    # JsonlTail accepts a compressed copy of every pattern. Prefer the plain file.
    for pattern in (name + suffix for name in patterns for suffix in ("", ".zst")):
        for path in scan_logs(root, pattern):
            # A Claude Code workflow's journal repeats its agents' results.
            if harness == "claude-code" and path.name == "journal.jsonl":
                continue
            stat = path.stat()
            if not S_ISREG(stat.st_mode):
                raise OSError(f"Expected a regular session log at {path}")
            # Match held-offsets.sql even after Codex moves a rollout to the archive.
            name = path.name if harness == "codex" else str(path.relative_to(root))
            name = name.removesuffix(".zst")
            session_path = name.split("/", 2)[2] if harness == "claude-code" else name
            session = sha256(os.fsencode(f"{stream}/{session_path}")).hexdigest()
            key = sha256(os.fsencode(name)).hexdigest()
            logs.setdefault(session, {}).setdefault(key, (path, stat))
    return logs


def measure(harness, stream, root, patterns, offsets, held_fragments, week_start, start, end, now):
    if root.is_symlink():
        root = root.resolve(strict=True)
    written_week = written = outside_count = files = absent = total_bytes = captured_bytes = 0
    for session, copies in scan_session_files(harness, stream, root, patterns).items():
        held = offsets.get(session, {})
        # Follow a project move only when the session path is unique on both sides.
        moved = next(iter(held.values())) if len(copies) == len(held) == 1 else None
        for key, (path, stat) in copies.items():
            written_week += stat.st_mtime > week_start
            written += stat.st_mtime > start
            should_check_window = stat.st_mtime >= end
            should_measure_capture = stat.st_mtime < now - 3600 and stat.st_size > 0
            if not should_measure_capture and not should_check_window:
                continue
            offset, hint = held.get(key, moved) or (None, 0)
            size_bytes, held_bytes, is_outside_window = read_log(
                path, stat.st_size, offset if should_measure_capture else None, should_check_window,
                should_measure_capture, start, end, harness, held_fragments.get((session, key)), hint
            )
            outside_count += is_outside_window
            if should_measure_capture and size_bytes:
                total_bytes += size_bytes
                captured_bytes += held_bytes
                files += 1
                absent += offset is None
    print("use", "session logs written", harness, written - outside_count, written, "24h", sep="\t")
    print("use", "session logs written", harness, written_week, written_week, "7d", sep="\t")
    if files:
        print("capture", "M1 transcript capture", stream, captured_bytes, total_bytes, "all", sep="\t")
        print("capture", "M1 files absent", stream, absent, files, "all", sep="\t")


claude = Path(os.environ.get("CLAUDE_CONFIG_DIR") or Path.home() / ".claude")
codex = Path(os.environ.get("CODEX_HOME") or Path.home() / ".codex")
gemini = Path(os.environ.get("SCRY_GEMINI_HOME") or Path.home() / ".gemini")
grok = Path(os.environ.get("GROK_HOME") or Path.home() / ".grok")
logs = {
    # Every depth rather than the collector's own patterns, so a log in a folder it doesn't
    # tail counts as absent.
    "claude-code": (claude, ["projects/" + "*/" * depth + "*.jsonl" for depth in range(1, 8)]),
    "codex": (codex, ["sessions/*/*/*/rollout-*.jsonl", "archived_sessions/rollout-*.jsonl"]),
    "antigravity": (gemini, [
        f"{folder}/brain/*/.system_generated/logs/transcript_full.jsonl"
        for folder in ("antigravity-cli", "antigravity")
    ]),
    "grok-build": (grok, ["sessions/*/*/updates.jsonl"]),
}
week_start, start, end, now = map(int, sys.argv[1:])
cache_home = Path(os.environ.get("XDG_CACHE_HOME") or Path.home() / ".cache")
gap_cache = cache_home / "scry" / "rollout-gaps"
previous_gaps = read_gaps(gap_cache)
current_gaps = {}
offsets = {}
held_fragments = {}
for row in sys.stdin:
    session, key, offset, digest, hint = row.rstrip("\n").split("\t")
    if digest:
        held_fragments.setdefault((session, key), set()).add((int(offset), digest))
    else:
        offsets.setdefault(session, {})[key] = int(offset), int(hint)
with Path(__file__).with_name("session-log-streams.tsv").open() as streams:
    for row in streams:
        if not row.startswith("#"):
            harness, stream = row.rstrip("\n").split("\t")
            # A rollout can move between listing and opening. Discard the partial
            # counts and scan this harness once more, surfacing persistent failures.
            try:
                measure(harness, stream, *logs[harness], offsets, held_fragments, week_start, start, end, now)
            except FileNotFoundError:
                measure(harness, stream, *logs[harness], offsets, held_fragments, week_start, start, end, now)
if previous_gaps != current_gaps:
    save_gaps(gap_cache, current_gaps)
