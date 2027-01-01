"""Exercise the hook without contacting GitHub."""

from pathlib import Path
import unittest
from unittest.mock import patch

import test_policy


class Policy(unittest.TestCase):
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


if __name__ == "__main__":
    unittest.main()
