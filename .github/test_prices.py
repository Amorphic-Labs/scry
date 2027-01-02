"""Check price alerts with synthetic lists and a stand-in for GitHub."""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

import price_sources

sys.path.insert(0, str(Path(__file__).parent / "actions/price-alert"))
import price_alert


class Sources(unittest.TestCase):
    def test_publication_needs_confirmation_a_maker_and_a_read_date(self):
        model = dict(id="gpt-demo", source="https://developers.openai.com/api/docs/pricing", read_on="2026-01-01")
        price_sources.check([model], True)
        with self.assertRaises(ValueError):
            price_sources.check([model], False)
        for change in [dict(source="https://models.dev/api.json"), dict(source="https://developers.openai.com.example.org/"),
                       dict(id="gemini-demo"), dict(read_on="2999-01-01"), dict(read_on="")]:
            with self.assertRaises(ValueError):
                price_sources.check([dict(model, **change)], True)


class Comparison(unittest.TestCase):
    @patch.dict(os.environ, GH_REPO="org/repo")
    @patch("price_alert.subprocess.run")
    @patch("price_alert.subprocess.check_output")
    def test_a_rerun_reuses_an_issue_closed_today(self, read, write):
        today = datetime.now(timezone.utc).isoformat()
        read.return_value = json.dumps([[dict(title="Prices", number=3, state="closed", closed_at=today)]])
        price_alert.alert("Prices", "another change")
        self.assertIn("state=all", read.call_args.args[0][2])
        write.assert_called_once_with(["gh", "issue", "reopen", "3", "--comment", "another change"], check=True)

    @patch.dict(os.environ, GH_REPO="org/repo")
    @patch("price_alert.subprocess.run")
    @patch("price_alert.subprocess.check_output")
    def test_a_second_difference_updates_the_open_issue_even_on_another_page(self, read, write):
        first = [{"title": "Prices", "pull_request": {}, "number": 1}, {"title": "Prices today", "number": 2}]
        read.return_value = json.dumps([first])
        price_alert.alert("Prices", "first")
        write.assert_called_once_with(["gh", "issue", "create", "--title", "Prices", "--body", "first"], check=True)
        read.return_value = json.dumps([first, [{"title": "Prices", "number": 3, "state": "open"}]])
        price_alert.alert("Prices", "second")
        write.assert_called_with(["gh", "issue", "comment", "3", "--body", "second"], check=True)
        read.side_effect = subprocess.CalledProcessError(1, "gh")
        with self.assertRaises(subprocess.CalledProcessError):
            price_alert.alert("Prices", "third")
        self.assertEqual(write.call_count, 2)

    def test_only_a_completed_comparison_with_differences_marks_the_job(self):
        model = dict(id="demo", release_date="2026-10-01", tool_call=True)
        rates = dict(mode="chat", litellm_provider="openai", input_cost_per_token=1,
                     cache_read_input_token_cost=1, cache_creation_input_token_cost=1,
                     cache_creation_input_token_cost_above_1hr=1, cache_creation_input_token_cost_above_12hr=1,
                     output_cost_per_token=1)
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            output = folder / "output"
            curl = folder / "curl"
            curl.write_text("""#!/bin/bash
while [[ $1 != -o ]]; do shift; done
cp "$TMPDIR/${2##*/}" "$2"
""")
            curl.chmod(0o755)
            env = dict(os.environ, TMPDIR=directory, PATH=f"{folder}:{os.environ['PATH']}", GITHUB_OUTPUT=str(output))

            def compare():
                output.write_text("")
                return subprocess.run(["just", "check-prices"], env=env, capture_output=True, text=True)

            def models(released, name="demo"):
                (folder / "models.json").write_text(json.dumps({
                    maker: {"models": {"demo": dict(model, id=name, release_date=released)}}
                    for maker in ["anthropic", "openai", "google", "xai"]
                }))

            (folder / "models.json").write_text("{}")
            self.assertNotEqual(compare().returncode, 0)
            self.assertEqual(output.read_text(), "")
            (folder / "litellm.json").write_text(json.dumps({"demo": rates}))
            self.assertNotEqual(compare().returncode, 0)
            self.assertEqual(output.read_text(), "")
            for released, code in [("2026-01-01", 0), ("2026-10-01", 1)]:
                models(released)
                result = compare()
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertEqual(output.read_text(), "differences=true\n" if code else "")
            models("2026-01-01")
            (folder / "litellm.json").write_text(json.dumps({"ada": rates}))
            self.assertIn("rate differs: ada", compare().stdout)
            self.assertEqual(output.read_text(), "differences=true\n")
            models("2026-10-01", "demo##[warning]text")
            self.assertNotIn("##[", compare().stdout)
            models("2026-10-01", "new\n::warning::")
            self.assertNotEqual(compare().returncode, 0)
            self.assertEqual(output.read_text(), "")


if __name__ == "__main__":
    unittest.main()
