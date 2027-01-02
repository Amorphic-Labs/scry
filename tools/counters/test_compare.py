"""Check the failure paths even on nights when the readers all match their lists."""

import json
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

import run
from compare import compare, projected, sessions
from run import changes


class Comparison(unittest.TestCase):
    def test_each_download_is_verified_before_extraction_even_from_cache(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, "TARGET", Path(directory)), \
                patch.object(run, "fetch", return_value=b"wrong archive") as fetch:
            pins = json.loads(run.PINS.read_text())
            for reader, pin in pins.items():
                for _ in range(2):
                    with self.assertRaisesRegex(ValueError, "integrity mismatch"):
                        run.install(reader, *pin, Path(directory) / reader)
            self.assertEqual(fetch.call_count, len(pins))

    def test_cchv_stops_even_when_a_bad_response_comes_from_a_stubborn_server(self):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, "TIMEOUT_SECONDS", 4):
            folder = Path(directory)
            root = folder / ".codex"
            root.mkdir()
            binary = folder / "cchv-server"
            binary.write_text("""#!/usr/bin/python3
import http.server, signal, sys
assert sys.argv[sys.argv.index("--host") + 1] == "127.0.0.1"
signal.signal(signal.SIGTERM, signal.SIG_IGN)
http.server.HTTPServer(("127.0.0.1", 3773), http.server.BaseHTTPRequestHandler).serve_forever()
""")
            binary.chmod(0o755)
            with self.assertRaises(subprocess.CalledProcessError) as failure:
                run.run("cchv", folder, root)
            self.assertIn(b"HTTP Error 501", failure.exception.stderr)

    def test_cchv_reports_each_cache_lifetime_and_codex_gross_input(self):
        tokens = dict(input=4, read=5, write5m=2, write1h=1, output=7, reasoning=3, nanoUSD=500)
        for codex in (True, False):
            split = dict(cache_creation_tokens_5m=0 if codex else 2, cache_creation_tokens_1h=0 if codex else 1)
            stats = dict(input_tokens=7 if codex else 4, cache_read_tokens=5, output_tokens=7,
                         context_breakdown=[split])
            report = {"sessions": [{"sessionId": "one", "models": [{"stats": stats}]}]}
            counts = sessions("cchv", report, codex)["one"]
            self.assertEqual(counts, projected("cchv", tokens, codex))
            stats["output_tokens"] += 1
            self.assertNotEqual(counts, sessions("cchv", report, codex)["one"])

    @patch("builtins.print")
    @patch("run.subprocess.check_output", return_value="abc123\n")
    @patch("run.compare")
    def test_the_report_records_the_revision_and_verdict_without_hiding_changes(self, compare_counts, _, output):
        with tempfile.TemporaryDirectory() as directory, patch.object(run, "TARGET", Path(directory)), \
                patch.object(run, "HERE", Path(directory)):
            group = Path(directory) / "groups" / "case"
            group.mkdir(parents=True)
            (group / "manifest.json").write_text('{"known": "call 1 input 5/4"}')
            (group / "independent.json").write_text('{"version": "1"}')
            (run.HERE / "differences.txt").write_text("cchv@2 case call 1 input 5/3 | One reply missing.")
            compare_counts.side_effect = ["call 1 input 5/4", "", "call 1 input 5/3"]
            self.assertFalse(run.check(group.parent, {"cchv": ["2", "digest"]}))
            output.assert_called_once()
            report = json.loads((run.TARGET / "differences.json").read_text())
            self.assertEqual(report["revision"], "abc123")
            self.assertEqual([(d["counter"], d["correct"], d["manifest/counter"]) for d in report["differences"]],
                             [("scry@abc123", "manifest", "call 1 input 5/4"),
                              ("cchv@2", "manifest", "call 1 input 5/3")])
            compare_counts.side_effect = ["call 1 input 5/4", "", "call 1 input 5/2"]
            self.assertTrue(run.check(group.parent, {"cchv": ["2", "digest"]}))
            output.assert_any_call("+ cchv@2 case call 1 input 5/2")
            report = json.loads((run.TARGET / "differences.json").read_text())
            self.assertEqual(report["differences"][-1]["correct"], "unreviewed")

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
