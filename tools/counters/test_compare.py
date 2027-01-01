"""Check the failure paths even on nights when the readers all match their lists."""

import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run
from compare import compare, projected, sessions
from run import changes


class Comparison(unittest.TestCase):
    def test_tokscale_compares_only_the_buckets_each_harness_reports(self):
        counts = dict(input=4, read=5, write5m=2, write1h=1, output=7, reasoning=3, nanoUSD=500)
        claude = dict(sessionId="one", input=4, cacheRead=5, cacheWrite=3, output=7, messageCount=1)
        session = "00000000-0000-7000-8000-000000000001"
        codex = dict(sessionId=f"rollout-2026-08-20T09-00-00-{session}", input=7, cacheRead=5,
                     output=4, reasoning=3, messageCount=1)
        for row, name, is_codex in [(claude, "one", False), (codex, session, True)]:
            got = sessions("tokscale", {"sessions": [row]}, is_codex)
            self.assertEqual(got[name], projected("tokscale", counts, is_codex))

    def test_reader_failures_never_reach_the_difference_list(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(run, "TARGET", Path(tmp)):
            group = Path(tmp) / "claude-test"
            root = group / ".claude"
            root.mkdir(parents=True)
            session = "00000000-0000-7000-8000-000000000001"
            control = f"{session}.jsonl"
            (root / control).write_text(session)
            (group / "manifest.json").write_text(json.dumps({"control": control}))
            binary = Path(tmp) / "bin" / "ccusage"
            binary.parent.mkdir()
            old = json.dumps({"sessions": [{"sessionId": session}]})
            for command, error in [
                ("exit 2", "can't be read .CalledProcessError"),
                ("exec sleep 10", "can't be read .TimeoutExpired"),
                (f"printf '%s' '{old}'", "read nothing"),
                (f"cat .claude/* >/dev/null; printf '%s' '{old}'", "can't be read .ValueError"),
                ("cat .claude/* >/dev/null; printf '%s' '{\"renamed\":[]}'", "can't be read .KeyError"),
            ]:
                with self.subTest(command=command), patch.object(run, "TIMEOUT_SECONDS", 1):
                    binary.write_text("#!/bin/sh\n" + command)
                    binary.chmod(0o755)
                    with self.assertRaisesRegex(RuntimeError, error):
                        run.collect(group, {"ccusage": binary.parent})

    def test_empty_and_zero_reports_are_never_agreement(self):
        row = dict(sessionId="one", input=0, cacheRead=0, cacheWrite=0, output=0, reasoning=0, cost=0, messageCount=0)
        for rows in ([], [row]):
            with self.assertRaisesRegex(RuntimeError, "read nothing"):
                sessions("tokscale", {"sessions": rows}, False)

    def test_a_changed_figure_retires_the_old_entry(self):
        self.assertEqual(changes({"known", "old"}, {"known", "new"}), ["+ new", "- old"])
        self.assertEqual(changes({"old"}, set()), ["- old"])

    def test_equal_sums_still_check_the_files_sessions_and_calls(self):
        def call(request, tokens):
            return dict(id=request, session="one", counts={"input": tokens})

        manifest = dict(files=["a", "b"], sessions=["one", "two"], calls=[call("a", 3), call("b", 5)])
        report = dict(files=["a", "a"], sessions=["one", "one"], calls=[call("a", 4), call("b", 4)])
        with tempfile.TemporaryDirectory() as folder:
            group = Path(folder)
            for name, body in [("manifest", manifest), ("scry", report)]:
                (group / f"{name}.json").write_text(json.dumps(body))
            self.assertEqual(compare(group, "scry"),
                             "a 1/2, b 1/0, session 1 1/2, session 2 1/0, call 1 input 3/4, call 2 input 5/4")

    def test_session_reports_cannot_hide_compensating_errors(self):
        def step(tokens):
            return {"sessions": [dict(sessionId="one", inputTokens=tokens, outputTokens=0,
                                      cacheReadTokens=0, cacheCreationTokens=0, modelBreakdowns=[], totalCost=0)]}

        manifest = dict(files=["a"], sessions=["one"], control="a",
                        calls=[dict(session="one", file="a", counts={"input": n}) for n in [3, 5]])
        with tempfile.TemporaryDirectory(prefix="claude-") as folder:
            group = Path(folder)
            (group / "manifest.json").write_text(json.dumps(manifest))
            (group / "ccusage.json").write_text(json.dumps([["a"], step(8), [step(4), step(8)]]))
            self.assertEqual(compare(group, "ccusage"), "call 1 input 3/4, call 2 input 5/4")
