"""Run from a clean checkout with the same stores as just test-int."""

import os
from pathlib import Path
import re
import subprocess
import time

import test_issues


def commands(path):
    header = path.read_text().split("\n\n", 1)[0].splitlines()
    if len(header) < 2 or not header[0] or not all(
        re.fullmatch(r"just test(-int)? scry-[a-z0-9-]+", line) for line in header[1:]
    ):
        raise ValueError(f"{path}: expected a description and crate test commands")
    return header[1:]


def run(command, patched):
    start = time.monotonic()
    # Never accept or leave behind a snapshot or a regression seed from a deliberate failure.
    env = os.environ | {"INSTA_UPDATE": "no", "PROPTEST_DISABLE_FAILURE_PERSISTENCE": "1",
                        "CARGO_TERM_COLOR": "never"}
    result = subprocess.run(command.split(), env=env, text=True, errors="replace",
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    print(f"{command} ({time.monotonic() - start:.1f}s, exit {result.returncode})", flush=True)
    if result.returncode == 0:
        return False
    # Nextest exits 100 for failed tests. A timeout or signal can have the same exit code.
    # Keep expected FAIL lines out of the weekly issue reporter's input.
    lines = [line for line in result.stdout.splitlines() if line.lstrip().startswith("FAIL ")]
    failures = sorted(set(test_issues.failures("\n".join(lines))))
    if not patched or result.returncode != 100 or not failures:
        print(result.stdout)
        result.check_returncode()
    for name in failures:
        print(f"  caught by {name}")
    return True


def main():
    if subprocess.check_output(["git", "status", "--porcelain"]):
        raise SystemExit("The weekly mistakes need a clean checkout")
    paths = sorted(Path("ci/mistakes").glob("*.patch"))
    numbers = [f"{n:02}" for n in range(1, 13)]
    primary = [p.stem.split("-", 1)[0] for p in paths if not p.name.endswith("-count.patch")]
    if primary != numbers:
        raise SystemExit("Expected one primary patch for each mistake from 01 to 12")

    checked = set()
    missed = set()
    # Group by crate so changes to scry-count do not repeatedly rebuild its dependents.
    for tests, path in sorted((commands(path), path) for path in paths):
        for command in tests:
            if command not in checked:
                print("Baseline", flush=True)
                run(command, patched=False)
                checked.add(command)
        print(path, flush=True)
        subprocess.run(["git", "apply", path], check=True)
        try:
            # Run the database suite even if a unit test already caught this patch.
            results = [run(command, patched=True) for command in tests]
            if not any(results):
                print(f"{path} survived")
                missed.add(path.stem.split("-", 1)[0])
        finally:
            subprocess.run(["git", "apply", "--reverse", path], check=True)
    # A second patch for the same mistake cannot make up for a missed one.
    caught = len(set(numbers) - missed)
    print(f"Caught {caught} of {len(numbers)} mistakes")
    return caught < 11 or bool(missed)


if __name__ == "__main__":
    raise SystemExit(main())
