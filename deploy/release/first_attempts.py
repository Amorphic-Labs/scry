"""Measure the last 50 completed CI pushes to main from GitHub's attempt history."""

import json
import os
import subprocess


def fetch(path):
    repo = os.environ["GITHUB_REPOSITORY"]
    return json.loads(subprocess.check_output(["gh", "api", f"repos/{repo}/actions/{path}"]))


def window():
    seen = set()
    counted = []
    replaced = []
    newer = None
    page = 1
    while len(counted) < 50:
        history = fetch(f"workflows/ci.yml/runs?branch=main&event=push&per_page=100&page={page}")
        runs = history["workflow_runs"]
        if len(runs) != min(100, history["total_count"] - (page - 1) * 100):
            raise ValueError(f"incomplete CI history on page {page}")
        if not runs:
            break
        for run in runs:
            # A push during pagination can move the last run onto the next page.
            if run["id"] in seen:
                continue
            seen.add(run["id"])
            attempt = f"runs/{run['id']}/attempts/1"
            first = run if run["run_attempt"] == 1 else fetch(attempt)
            # A rerun cannot begin until its first attempt has finished.
            if (first["id"] != run["id"] or first["run_attempt"] != 1
                    or (run["run_attempt"] > 1 and first["status"] != "completed")
                    or (first["status"] == "completed" and not first["conclusion"])):
                raise ValueError(f"cannot verify first attempt for run {run['id']}")
            # Main queues one pending run. A newer push displaces it before any job starts.
            if (first["conclusion"] == "cancelled" and newer
                    and newer["head_sha"] != run["head_sha"]
                    and newer["created_at"] <= first["updated_at"]
                    and fetch(f"{attempt}/jobs")["total_count"] == 0):
                replaced.append(run["id"])
            elif first["status"] == "completed":
                counted.append((run["id"], first["conclusion"]))
            newer = run
            if len(counted) == 50:
                break
        if len(runs) < 100:
            break
        page += 1
    return counted, replaced


def main():
    counted, replaced = window()
    passed = sum(conclusion == "success" for _, conclusion in counted)
    report = (f"Main CI passed on the first attempt in {passed} of {len(counted)} completed runs. "
              f"Excluded {len(replaced)} queued runs replaced by newer commits.")
    print(report)
    if summary := os.getenv("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as output:
            print(report, file=output)
            for run, conclusion in counted:
                print(f"- {run} (attempt 1) {conclusion}", file=output)
            for run in replaced:
                print(f"- {run} (replaced)", file=output)
    return len(counted) != 50 or passed < 49


if __name__ == "__main__":
    raise SystemExit(main())
