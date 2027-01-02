"""One of five parallel batches per weekly clock."""

import json
import os
from pathlib import Path
import random
import re
import subprocess
import sys
import tempfile

from test_issues import record_failures

LIBRARY = "/usr/lib/x86_64-linux-gnu/faketime/libfaketime.so.1"


def shuffled_config(names, seed):
    # Nextest schedules higher priorities first. Shuffle names into priority groups
    # so one nextest invocation still bounds parallelism and applies the usual filters.
    order = sorted(set(names))
    random.Random(seed).shuffle(order)
    config = Path(".config/nextest.toml").read_text()
    for priority in range(min(100, len(order))):
        group = "|".join(re.escape(name).replace("/", r"\/") for name in order[priority::100])
        config += f'\n[[profile.ci.overrides]]\nfilter = {json.dumps("test(/^(" + group + ")$/)")}\npriority = {priority}\n'
    return config


def clock():
    start = os.environ.get("START")
    if not start:
        return {}
    # A file keeps the time a test gave it: only the clock is shifted.
    return {"FAKETIME": "@" + start, "FAKETIME_DONT_FAKE_MONOTONIC": "1", "NO_FAKE_STAT": "1",
            "LD_PRELOAD": LIBRARY}


def rust_clock():
    # Preloading the scheduler itself interferes with process supervision.
    env = clock()
    if env:
        env["TEST_CLOCK"] = env.pop("LD_PRELOAD")
        env["CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER"] = f"bash {Path('tools/test-clock.sh').resolve()}"
    return env


def test_names(ignored):
    tests = json.loads(subprocess.check_output([
        "cargo", "nextest", "list", "--locked", "--workspace", "--run-ignored",
        "only" if ignored else "default", "--message-format", "json"]))
    return [name for suite in tests["rust-suites"].values() for name, case in suite["testcases"].items()
            if case["filter-match"]["status"] == "matches"]


def failed_suite(command, env, cwd=".", report="target/nextest/ci/tests.xml"):
    status = subprocess.run(command, cwd=cwd, env=os.environ | env)
    if status.returncode:
        record_failures(Path(cwd) / report)
    return status.returncode != 0


def stores():
    return failed_suite(["just", "test-int-all"], rust_clock() | {"NEXTEST_TEST_THREADS": "8"})


def main():
    nextest = ["cargo", "nextest"]
    names = test_names(False)
    failed = False
    with tempfile.TemporaryDirectory() as directory:
        config = Path(directory) / "nextest.toml"
        for round_number in range(5):
            seed = random.randrange(1, 2**31)
            print(f"Round {round_number + 1}, seed {seed}", flush=True)
            config.write_text(shuffled_config(names, seed))
            failed |= failed_suite([*nextest, "--config-file", config, "run", "--locked",
                                    "--workspace", "--status-level", "fail"], rust_clock() if not round_number else {})
            failed |= failed_suite(["node_modules/.bin/vp", "test", "run", "--sequence.shuffle",
                                    f"--sequence.seed={seed}", "--reporter=default", "--reporter=junit",
                                    "--outputFile.junit=tests.xml"], clock() if not round_number else {}, "web", "tests.xml")
    return stores() or failed


def weekly(batch):
    seed = random.randrange(1, 2**31)
    print(f"Batch {batch}, seed {seed}", flush=True)
    with tempfile.TemporaryDirectory() as directory:
        config = Path(directory) / "nextest.toml"
        config.write_text(shuffled_config(test_names(True), seed))
        os.environ["SHUFFLE_CONFIG"] = str(config)
        # Build the unit tests on just one runner per zone. Its five rounds include
        # the shifted date once, and each runner handles one full integration round.
        failed = main() if batch == 1 else stores()
        failed |= failed_suite(["just", "test-e2e"], rust_clock() | {"NEXTEST_TEST_THREADS": "4"})
    browser = clock()
    browser["BROWSER_CLOCK"] = browser.pop("LD_PRELOAD", "")
    failed |= failed_suite(["just", "web-browser"], browser | {"SHUFFLE_SEED": str(seed)},
                           report="web/apps/app/tests.xml")
    return failed


if __name__ == "__main__":
    raise SystemExit(weekly(int(sys.argv[1])))
