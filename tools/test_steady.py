"""Exercise the hook and both issue paths without contacting GitHub."""

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest.mock import patch

import mistakes
import steady
import test_issues
import test_policy

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "deploy/release"))
import first_attempts


class History(unittest.TestCase):
    @patch("first_attempts.fetch")
    def test_only_a_displaced_pending_run_leaves_the_window(self, fetch):
        def run(number, conclusion="cancelled"):
            return dict(id=number, status="completed", conclusion=conclusion, run_attempt=1,
                        created_at=number, updated_at=number + 1, head_sha=str(number))

        fetch.side_effect = [
            {"total_count": 5, "workflow_runs": [run(6, "success"), run(5), run(4), run(2), run(1, "skipped")]},
            {"total_count": 0}, {"total_count": 1},
        ]
        self.assertEqual(first_attempts.window(), (
            [(6, "success"), (4, "cancelled"), (2, "cancelled"), (1, "skipped")], [5]))

    @patch("first_attempts.fetch")
    def test_incomplete_history_cannot_be_filled_with_older_successes(self, fetch):
        success = dict(status="completed", conclusion="success", run_attempt=1)
        older = [dict(success, id=i) for i in range(50)]
        pending = [dict(success, id=i, status="queued", conclusion=None) for i in range(100, 200)]
        fetch.side_effect = [dict(total_count=250, workflow_runs=pending),
                             dict(total_count=250, workflow_runs=older)]
        with self.assertRaisesRegex(ValueError, "page 2"):
            first_attempts.window()
        rerun = dict(success, id=50, run_attempt=2)
        for attempt in [rerun, dict(success, id=49), dict(success, id=50, conclusion=None),
                        dict(success, id=50, status="queued", conclusion=None)]:
            fetch.side_effect = [dict(total_count=51, workflow_runs=[rerun, *older]), attempt]
            with self.assertRaisesRegex(ValueError, "attempt"):
                first_attempts.window()

    @patch("first_attempts.fetch")
    def test_a_manual_cancellation_and_a_cancelled_job_both_cost_a_pass(self, fetch):
        def run(i, conclusion):
            return dict(id=i, status="completed", conclusion=conclusion, run_attempt=1,
                        created_at=i, updated_at=i + 1, head_sha=str(i))

        runs = [run(52, "cancelled"), run(51, "cancelled"), *[run(i, "success") for i in range(50)]]
        fetch.side_effect = [dict(total_count=len(runs), workflow_runs=runs), dict(total_count=1)]
        self.assertTrue(first_attempts.main())

    @patch("first_attempts.window")
    def test_a_short_window_cannot_pass(self, window):
        window.return_value = ([(i, "success") for i in range(49)], [])
        self.assertTrue(first_attempts.main())


class Policy(unittest.TestCase):
    def test_only_real_waits_need_an_entry(self):
        source = """#[tokio::test(start_paused = true)]
async fn advance() {
    // test-wait: advance virtual time.
    tokio::time::sleep(period).await;
    // test-wait: wait for the signal.
    signal.notified().await;
}
"""
        path = Path("tests/a.rs")
        self.assertFalse(list(test_policy.check_timing(path, source)))
        [(line, message)] = test_policy.check_timing(path, source.replace("tokio::time", "std::thread"))
        self.assertEqual(line, 4)
        self.assertIn("tools/timed-tests.txt", message)

    def test_retry_options_ignore_comments_and_handle_quoted_titles(self):
        path = Path("example.test.ts")
        source = """// test.describe.configure({ retries: 2 })
const fixture = 'test.describe.configure({ retries: 2 })';
it("doesn't retry", { retry: 2 }, visit);
"""
        self.assertEqual([n for n, _ in test_policy.violations(path, source)], [3])

    def test_new_timers_cannot_use_a_comment_or_copy_an_existing_wait(self):
        for path, source in [("tests/a.rs", "// test-wait: poll until ready\nsleep(period);"),
                             ("page.browser.ts", "// test-wait: hold a response\nawait delay(10);")]:
            self.assertEqual(len(list(test_policy.check_timing(Path(path), source))), 1)
        path = Path("crates/cli/tests/support/process.rs")
        source = path.read_text()
        self.assertFalse(list(test_policy.check_timing(path, source)))
        self.assertTrue(list(test_policy.check_timing(path, source + source)))

    def test_no_runner_retries_tests(self):
        for source in ['test.describe.configure({ retries: 2 })', 'it("example", { retry: 1 }, visit)']:
            self.assertTrue(list(test_policy.violations(Path("a.test.ts"), source)))
        profiles = tomllib.loads(Path(".config/nextest.toml").read_text())["profile"]
        for profile in profiles.values():
            for options in [profile, *profile.get("overrides", [])]:
                self.assertEqual(options.get("retries", 0), 0)
        for path, option in [("web/apps/app/playwright.config.ts", "retries"), ("web/vite.config.ts", "retry")]:
            source = Path(path).read_text()
            self.assertIn(f"{option}: 0,", source)
            self.assertNotRegex(source, rf"\b{option}:\s*(?!\s*0,)\S")
        for path in [".github/workflows/ci.yml", ".github/workflows/steady.yml", "justfile", "tools/steady.py"]:
            self.assertNotRegex(Path(path).read_text(), r"NEXTEST_RETRIES|--retries|(?:playwright|vp) test .*--retry")

    def test_rust_scope_and_clock(self):
        source = """
fn serve() { sleep(period); }
#[test] fn waiting() { sleep(period); }
#[cfg(test)]
mod tests {
    #[tokio::test(start_paused = true)]
    async fn advance() {
        tokio::time::sleep(period).await;
        std::thread::sleep(period);
    }
    fn helper() {
        sleep(period);
        // test-wait: measure elapsed time.
        sleep(period);
    }
}
fn resume() { sleep(period); }
"""
        self.assertEqual([n for n, _ in test_policy.violations(Path("src/main.rs"), source)], [3, 9, 12])

    def test_a_paused_clock_skips_an_imported_sleep(self):
        source = """
#[tokio::test(start_paused = true)]
async fn advance() {
    use %s;
    sleep(period).await;
    std::thread::sleep(period);
}
"""
        for name, lines in [("tokio::time::sleep", [6]), ("tokio::time::{Instant, sleep}", [6]), ("std::thread::sleep", [5, 6])]:
            self.assertEqual([n for n, _ in test_policy.violations(Path("tests/a.rs"), source % name)], lines, name)

    def test_web_timers_and_skips(self):
        source = """
test.skip("skipped", visit);
test.fixme("later", visit);
await page.waitForTimeout(1);
setTimeout(resolve, 1);
// test-wait: simulate a slow server.
setTimeout(resolve, 1);
"""
        self.assertEqual([n for n, _ in test_policy.violations(Path("a.browser.ts"), source)], [2, 3, 4, 5])

    def test_helpers_and_aliases(self):
        rust = """
use std::thread::sleep as pause;
fn helper() { pause(period); }
macro_rules! wait { () => { std::thread::sleep(period) } }
#[ignore = ""]
let text = "sleep(10)"; // sleep(10)
"""
        web = """
import { setTimeout as wait } from "node:timers/promises";
await wait(100);
await new Promise(resolve => setTimeout(resolve, 100));
for (const name of names) test.skip(name, check);
await page.waitForTimeout(10);
await delay(100);
await delay("infinite");
const skip = options.skip;
const rest = iterator.skip(1);
const text = 'test.skip("example")';
"""
        self.assertEqual([n for n, _ in test_policy.violations(Path("tests/a.rs"), rust)], [3, 4, 5])
        self.assertEqual([n for n, _ in test_policy.violations(Path("browser/pages.ts"), web)], [3, 4, 5, 6, 7])

    @patch("test_policy.open_issue", side_effect=lambda number: number == "42")
    def test_skips_need_services_or_an_open_issue(self, _):
        source = """
#[ignore]
#[ignore = "needs the services"]
#[ignore = "closed #41"]
// #42
#[ignore]
"""
        self.assertEqual([n for n, _ in test_policy.violations(Path("tests/a.rs"), source)], [2, 4])


class Scheduling(unittest.TestCase):
    def test_the_weekly_matrix_leaves_room_for_pull_requests(self):
        workflow = Path(".github/workflows/steady.yml").read_text()
        repeat = workflow.split("  repeat:\n")[1].split("  mistakes:\n")[0]
        self.assertIn("max-parallel: 4", repeat)
        self.assertIn("batch: [1, 2, 3, 4, 5]", repeat)
        self.assertEqual(repeat.count("- zone: "), 4)

    @patch.dict(os.environ, START="2028-12-31 23:59:00")
    @patch("steady.test_names", return_value=["case"])
    @patch("steady.subprocess.run")
    def test_every_clock_gets_five_complete_rounds(self, run, _):
        run.return_value = subprocess.CompletedProcess([], 0)
        for batch in range(1, 6):
            self.assertFalse(steady.weekly(batch))
        commands = [call.args[0] for call in run.call_args_list]
        self.assertEqual(sum(command[0] == "cargo" for command in commands), 5)
        self.assertEqual(sum("--sequence.shuffle" in command for command in commands), 5)
        for recipe in ["test-int-all", "test-e2e", "web-browser"]:
            calls = [call for call in run.call_args_list if call.args[0] == ["just", recipe]]
            self.assertEqual(len(calls), 5)
            for call in calls:
                env = call.kwargs["env"]
                if recipe == "web-browser":
                    self.assertTrue(env["SHUFFLE_SEED"])
                    self.assertEqual(env["BROWSER_CLOCK"], steady.LIBRARY)
                else:
                    self.assertTrue(env["SHUFFLE_CONFIG"])
                    self.assertEqual(env["TEST_CLOCK"], steady.LIBRARY)
                    self.assertEqual(env["NEXTEST_TEST_THREADS"], "4" if recipe == "test-e2e" else "8")

    def test_each_test_gets_one_priority(self):
        names = ["tests::a", "tests::b", "tests::c"]
        config = steady.shuffled_config(names, 42)
        self.assertEqual(config, steady.shuffled_config(reversed(names), 42))
        overrides = tomllib.loads(config)["profile"]["ci"]["overrides"]
        self.assertEqual({entry["priority"] for entry in overrides}, {0, 1, 2})
        self.assertEqual({entry["filter"] for entry in overrides}, {f"test(/^({name})$/)" for name in names})


    @patch.dict(os.environ, START="2028-02-29 12:00:00")
    @patch("steady.subprocess.check_output", return_value='{"rust-suites": {}}')
    @patch("steady.subprocess.run")
    def test_first_round_and_stores_get_the_clock_and_an_early_failure_sticks(self, run, _):
        run.side_effect = [steady.subprocess.CompletedProcess([], code) for code in [1] + [0] * 10]
        self.assertTrue(steady.main())
        self.assertEqual(len(run.call_args_list), 11)
        for index, call in enumerate(run.call_args_list):
            env = call.kwargs["env"]
            self.assertEqual("TEST_CLOCK" in env, index in {0, 10})
            self.assertEqual(env.get("LD_PRELOAD") == steady.LIBRARY, index == 1)


@patch("builtins.print")
class Mistakes(unittest.TestCase):
    @patch("mistakes.subprocess.run")
    def test_only_a_named_test_failure_after_a_green_baseline_counts(self, run, output):
        command = "just test scry-count"
        failed = "  FAIL [ 0.012s] (  1/42) scry-count tests::ownership_cases"
        for code, log in [(101, failed), (100, "TIMEOUT [ 60s] crate test"), (100, "")]:
            run.return_value = subprocess.CompletedProcess([], code, log)
            with self.assertRaises(subprocess.CalledProcessError):
                mistakes.run(command, patched=True)
        run.return_value = subprocess.CompletedProcess([], 100, failed)
        with self.assertRaises(subprocess.CalledProcessError):
            mistakes.run(command, patched=False)
        output.reset_mock()
        self.assertTrue(mistakes.run(command, patched=True))
        output.assert_any_call("  caught by scry-count tests::ownership_cases")
        log = "\n".join(c.args[0] for c in output.call_args_list)
        self.assertEqual(list(test_issues.failures(log)), [])

    def test_every_patch_applies(self, output):
        # A change to the lines a mistake is put into changes its patch too.
        for patch_file in Path("ci/mistakes").glob("*.patch"):
            with self.subTest(patch_file.name):
                subprocess.run(["git", "apply", "--check", patch_file], check=True)

    @patch("mistakes.subprocess.check_output", return_value=b"")
    @patch("mistakes.subprocess.run")
    @patch("mistakes.run")
    def test_every_patch_is_reversed_even_when_the_build_fails(self, run, git, status, output):
        run.side_effect = [False, subprocess.CalledProcessError(101, "just")]
        with self.assertRaises(subprocess.CalledProcessError):
            mistakes.main()
        applied, reversed_patch = [call.args[0] for call in git.call_args_list]
        self.assertEqual(reversed_patch, ["git", "apply", "--reverse", applied[-1]])

    @patch("mistakes.subprocess.check_output", return_value=b"")
    @patch("mistakes.subprocess.run")
    @patch("mistakes.run")
    def test_a_second_patch_cannot_cover_a_survivor(self, run, git, status, output):
        run.side_effect = lambda command, patched: patched
        self.assertFalse(mistakes.main())
        run.side_effect = lambda command, patched: patched and command != "just test scry-harness-codex"
        self.assertTrue(mistakes.main())
        output.assert_any_call("Caught 11 of 12 mistakes")


class Issues(unittest.TestCase):
    @patch("builtins.print")
    def test_junit_keeps_the_full_name_when_the_log_truncates_it(self, output):
        with tempfile.TemporaryDirectory() as directory:
            report = Path(directory) / "tests.xml"
            report.write_text("""<testsuite><testcase name="passed"/><testcase name="skipped"><skipped/>
                </testcase><testcase name="full name" classname="suite"><failure/></testcase>
                <testcase name="timed out"><error/></testcase></testsuite>""")
            test_issues.record_failures(report)
        log = "FAIL [ 1s] truncated\n" + "\n".join(
            "2028-01-01T00:00:00Z " + call.args[0] for call in output.call_args_list)
        self.assertEqual(list(test_issues.failures(log)), ["suite full name", "timed out"])

    @patch.dict(os.environ, GITHUB_REPOSITORY="org/repo", GITHUB_SERVER_URL="https://example.org",
                GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="2")
    @patch("test_issues.failed_jobs", return_value=[(1, {"id": 5, "name": "web"}, 2)])
    @patch("test_issues.gh", return_value="setup failed")
    def test_an_unidentified_failure_stops_the_reporter_without_a_job_issue(self, gh, _):
        with self.assertRaisesRegex(RuntimeError, "jobs .*5"):
            test_issues.report(False)
        self.assertEqual([call.args[0] for call in gh.call_args_list], ["api"])

    def test_runner_summaries(self):
        log = """
2028-12-31T23:59:00Z    FAIL [  0.002s] (  1/120) scry-store tests::one
     TIMEOUT [ 60.000s] scry-store tests::two
     SIGSEGV [  0.004s] scry-agent tests::three
\x1b[31m FAIL \x1b[0m app/file.test.tsx > suite > name
  1) [dark] › browser/file.browser.ts:52:1 › back ─────
"""
        self.assertEqual(list(test_issues.failures(log)), [
            "scry-store tests::one", "scry-store tests::two", "scry-agent tests::three",
            "app/file.test.tsx > suite > name",
            "[dark] › browser/file.browser.ts › back"])

    @patch("test_issues.pages")
    def test_partial_rerun_after_two_failures(self, pages):
        failed = {"name": "rust", "conclusion": "failure"}
        passed = dict(failed, conclusion="success")
        pages.side_effect = [[passed], [failed], [failed, dict(failed, name="old name")]]
        self.assertEqual(list(test_issues.failed_jobs("jobs", 3, False)), [(2, failed, 3), (1, failed, 3)])
        pages.side_effect = [[passed], [], [failed]]
        self.assertEqual(list(test_issues.failed_jobs("jobs", 3, False)), [(1, failed, 3)])
        pages.side_effect = [[], [passed, dict(failed, name="reruns")], [failed]]
        self.assertEqual(list(test_issues.failed_jobs("jobs", 3, False)), [(1, failed, 2)])
        pages.side_effect = [[passed], [passed], [failed]]
        self.assertEqual(list(test_issues.failed_jobs("jobs", 3, False)), [])

    @patch("test_issues.pages")
    def test_only_jobs_that_recovered_are_reported(self, pages):
        jobs = [{"name": name, "conclusion": "failure"} for name in ("rust", "web", "before")]
        pages.side_effect = [[{"name": name, "conclusion": "success"} for name in ("rust", "web", "after")], jobs]
        self.assertEqual(list(test_issues.failed_jobs("jobs", 2, False)), [(1, jobs[0], 2), (1, jobs[1], 2)])

    @patch.dict(os.environ, GITHUB_REPOSITORY="org/repo", GITHUB_SERVER_URL="https://example.org",
                GITHUB_RUN_ID="123", GITHUB_RUN_ATTEMPT="2")
    def test_weekly_and_rerun_share_an_issue(self):
        jobs = [{"id": n, "name": str(n), "conclusion": "failure"} for n in (1, 2)]
        writes = []

        def github(*args):
            if args[0] == "issue":
                writes.append(args)
            elif "/issues?" in args[1]:
                return json.dumps([[{"title": writes[0][3], "number": 42}]] if writes else [[]])
            elif args[1].endswith("/logs"):
                return "FAIL [ 0.01s] crate tests::one\n" * 20
            else:
                if writes and "/attempts/2/" in args[1]:
                    return json.dumps([{"jobs": [dict(job, conclusion="success") for job in jobs]}])
                return json.dumps([{"jobs": jobs}])

        with patch("test_issues.gh", side_effect=github):
            test_issues.report(True)
            test_issues.report(False)
        self.assertEqual(len(writes), 2)
        self.assertEqual(writes[0][:4], ("issue", "create", "--title", "Unsteady test: crate tests::one"))
        self.assertEqual(writes[1][:3], ("issue", "comment", "42"))
        for attempt in (1, 2):
            self.assertIn(f"/runs/123/attempts/{attempt}", writes[1][-1])


if __name__ == "__main__":
    unittest.main()
