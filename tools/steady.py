"""One quarter of the weekly run. Print each seed before scheduling its tests."""

import json
import os
from pathlib import Path
import random
import re
import subprocess
import tempfile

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


def main():
    nextest = ["cargo", "nextest"]
    tests = json.loads(subprocess.check_output(
        [*nextest, "list", "--locked", "--workspace", "--message-format", "json"]))
    names = [name for suite in tests["rust-suites"].values() for name, case in suite["testcases"].items()
             if not case["ignored"] and case["filter-match"]["status"] == "matches"]
    failed = False
    with tempfile.TemporaryDirectory() as directory:
        config = Path(directory) / "nextest.toml"
        for round_number in range(5):
            seed = random.randrange(1, 2**31)
            print(f"Round {round_number + 1}, seed {seed}", flush=True)
            config.write_text(shuffled_config(names, seed))
            rust = subprocess.run([*nextest, "--config-file", config, "run", "--locked",
                                   "--workspace", "--status-level", "fail"],
                                  env=os.environ | (rust_clock() if not round_number else {}))
            web = subprocess.run(["node_modules/.bin/vp", "test", "run", "--sequence.shuffle",
                                  f"--sequence.seed={seed}"], cwd="web",
                                 env=os.environ | (clock() if not round_number else {}))
            failed |= rust.returncode != 0 or web.returncode != 0
    stores = subprocess.run(["just", "test-int-all"],
                            env=os.environ | rust_clock() | {"NEXTEST_TEST_THREADS": "8"})
    return failed or stores.returncode != 0


if __name__ == "__main__":
    raise SystemExit(main())
