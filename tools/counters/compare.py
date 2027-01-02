"""Compare the inventory and each reply. Counts below are mutually exclusive except reasoning."""

import json
import re
from collections import Counter, defaultdict


def sessions(reader, report, codex):
    rows = defaultdict(Counter)
    for row in report["sessions"]:
        session = row["sessionId"]
        if codex and reader != "cchv":
            match = re.fullmatch(r"(?:.*/)?rollout-\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-([\da-f-]{36})", session)
            if not match:
                raise ValueError("unexpected rollout name")
            session = match[1]
        if reader == "cchv":
            counts = Counter()
            for model in row["models"]:
                stats = model["stats"]
                counts.update(input=stats["input_tokens"], read=stats["cache_read_tokens"], output=stats["output_tokens"])
                for tier in stats["context_breakdown"]:
                    counts.update(write5m=tier["cache_creation_tokens_5m"], write1h=tier["cache_creation_tokens_1h"])
        elif reader == "ccusage":
            counts = Counter(input=row["inputTokens"], read=row["cacheReadTokens"], output=row["outputTokens"])
            if codex:
                counts.update(write5m=row["cacheCreationTokens"], reasoning=row["reasoningOutputTokens"])
            else:
                hour = sum(model["cacheCreation1hTokens"] for model in row["modelBreakdowns"])
                counts.update(write5m=row["cacheCreationTokens"] - hour, write1h=hour)
            counts["nanoUSD"] = round(row["costUSD" if codex else "totalCost"] * 1e9)
        else:
            counts = Counter(input=row["input"], read=row["cacheRead"], output=row["output"],
                             calls=row["messageCount"])
            if codex:
                counts.update(output=row["reasoning"], reasoning=row["reasoning"])
            else:
                counts["write"] = row["cacheWrite"]
        if any(type(n) is not int or n < 0 for n in counts.values()):
            raise ValueError("unexpected session count")
        rows[session].update(counts)
    if not any(row[field] for row in rows.values() for field in ("input", "output", "read", "write", "write5m", "write1h")):
        raise RuntimeError(f"{reader} read nothing")
    return rows


def t3_calls(cache, manifest):
    # In scan cache v23 a range into an earlier file represents shared Claude records.
    # The first occurrence of each dedupe key owns it. The summary below checks that the
    # resulting counts also reached the report, including any cross-file deduplication.
    by_time = {call["at"]: call["id"] for call in manifest["calls"]}
    seen = set()
    calls = {}
    for file in cache["files"].values():
        for row in file["r"] + file["t"]:
            if isinstance(row[0], str) and len(row) == 3:
                continue
            if len(row) not in (12, 13, 14):
                raise ValueError("unexpected T3 Code cache record")
            at, _, index, uncached, read, written, output, reasoning, key = row[:9]
            if key is not None:
                if key in seen:
                    continue
                seen.add(key)
            session = cache["sessions"][index]
            if key is None:
                # Old rollouts lack response ids. Their usage event has the reply's timestamp.
                request = by_time.get(at, str(at))
            elif file["p"] == "codex":
                request = json.loads(key)[2]
            else:
                message, request, *_ = key.split(":")
                request = request or message
            hour = row[13] if len(row) > 13 else 0
            counts = Counter(input=uncached, read=read, write5m=written-hour, write1h=hour,
                             output=output, reasoning=reasoning)
            # A separate advisor record belongs to the executor's reply.
            if key and ":advisor:" in key:
                calls[session, request].update(counts)
            else:
                if (session, request) in calls:
                    raise ValueError(f"duplicate T3 Code record {session} {request}")
                calls[session, request] = counts
    return [{"session": s, "id": r, "counts": c} for (s, r), c in calls.items()]


def projected(reader, counts, codex):
    row = Counter(counts)
    if reader == "cchv":
        del row["nanoUSD"], row["reasoning"]
        if codex:
            row["input"] += row.pop("write5m") + row.pop("write1h")
    if reader == "tokscale":
        row["write"] = row.pop("write5m") + row.pop("write1h")
        row["calls"] = 1
        if codex:
            row["input"] += row.pop("write")
        else:
            del row["reasoning"]
    if reader == "ccusage":
        del row["write1h" if codex else "reasoning"]
    if reader in ("independent", "t3", "tokscale"):
        del row["nanoUSD"]
    return row


def compare(group, reader):
    def load(name):
        return json.loads((group / f"{name}.json").read_text())

    manifest = load("manifest")
    codex = group.name.startswith("codex")
    calls = manifest["calls"]
    expected = [projected(reader, call["counts"], codex) for call in calls]
    differences = []

    def number(session):
        if session in manifest["sessions"]:
            return str(manifest["sessions"].index(session) + 1)
        return session

    def check(label, wanted, got):
        if wanted != got:
            differences.append(f"{label} {wanted}/{got}")

    def compare_counts(label, wanted, got):
        changes = [f"{field} {wanted[field]}/{got[field]}" for field in sorted(wanted.keys() | got.keys())
                   if wanted[field] != got[field]]
        if changes:
            differences.append(f"{label} " + " ".join(changes))

    if reader in ("scry", "independent"):
        report = load(reader)
        files, found, actual = report["files"], report["sessions"], report["calls"]
    else:
        files, report, steps = load(reader)
        if reader == "t3":
            summary, cache = report
            actual = t3_calls(cache, manifest)
            found = sorted({call["session"] for call in actual})
            totals = summary["totals"]
            wanted = sum(expected, Counter())
            wanted["write"] = wanted.pop("write5m", 0) + wanted.pop("write1h", 0)
            got = Counter(input=totals["uncachedInputTokens"], read=totals["cachedInputTokens"],
                          write=totals["cacheCreationTokens"], output=totals["outputTokens"],
                          reasoning=totals["reasoningTokens"])
            if not sum(got.values()):
                raise RuntimeError("T3 Code read nothing")
            wanted["records"] = len(calls)
            got["records"] = sum(bucket["records"] for bucket in summary["buckets"])
            compare_counts("summary", wanted, got)
        else:
            rows = sessions(reader, report, codex)
            found = list(rows)
            check("session rows", len(found), len(report["sessions"]))
            # Control first, then each file in manifest order. Keep signed differences so a
            # previously counted reply moving to another session is visible on both sides.
            before = {}
            order = sorted(range(len(calls)), key=lambda i: calls[i]["file"] != manifest["control"])
            for i, step in zip(order, steps, strict=True):
                after = sessions(reader, step, codex)
                owner = calls[i]["session"]
                changes = {}
                for session in sorted(before.keys() | after.keys()):
                    delta = after.get(session, Counter()).copy()
                    delta.subtract(before.get(session, {}))
                    if any(delta.values()):
                        changes[session] = delta
                label = f"call {i+1}"
                if len(changes) == 1 and owner not in changes:
                    other = next(iter(changes))
                    check(f"{label} owner", number(owner), number(other))
                    owner = other
                compare_counts(label, expected[i], changes.pop(owner, Counter()))
                for session, delta in changes.items():
                    compare_counts(f"{label} in session {number(session)}", Counter(), delta)
                before = after
            # The final suffix can add a malformed reply or an entire duplicate file.
            for session in sorted(before.keys() | rows.keys()):
                compare_counts(f"tail in session {number(session)}", before.get(session, Counter()), rows.get(session, Counter()))

    for field, observed in [("files", files), ("sessions", found)]:
        wanted = Counter(manifest[field])
        got = Counter(observed)
        for name in sorted(wanted.keys() | got.keys()):
            check(f"session {number(name)}" if field == "sessions" else name, wanted[name], got[name])
    if reader in ("scry", "independent", "t3"):
        if not actual or not any(sum(c["counts"].values()) for c in actual):
            raise RuntimeError(f"{reader} read nothing")
        by_id = defaultdict(list)
        for call in actual:
            by_id[call["id"]].append(call)
        for i, call in enumerate(calls):
            matches = by_id[call["id"]]
            label = f"call {i+1}"
            if not matches:
                check(label, 1, 0)
                continue
            match = next((entry for entry in matches if entry["session"] == call["session"]), matches[0])
            matches.remove(match)
            check(f"{label} owner", number(call["session"]), number(match["session"]))
            compare_counts(label, expected[i], Counter(match["counts"]))
        for request, entries in sorted(by_id.items()):
            for entry in entries:
                label = f"{request} in session {number(entry['session'])}"
                compare_counts(label, Counter(), Counter(entry["counts"], calls=1))
    return ", ".join(differences)
