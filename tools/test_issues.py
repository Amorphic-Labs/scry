"""File one issue per failing test, even across shards and workflow attempts."""

import hashlib
import json
import os
import re
import subprocess
import sys
import xml.etree.ElementTree as ET
from pathlib import Path


def record_failures(path):
    # Save only the test identity in the job log. A later suite can overwrite its JUnit file.
    if path.is_file():
        for case in ET.parse(path).iter("testcase"):
            if case.find("failure") is not None or case.find("error") is not None:
                name = " ".join(filter(None, [case.get("classname"), case.attrib["name"]]))
                print("Failed test " + json.dumps(name))


def gh(*args):
    return subprocess.check_output(["gh", *args], text=True, errors="replace")


def job_log(path):
    # Newer releases of gh refuse a log's colours without this flag, which older ones don't know.
    try:
        return gh("api", path, "--allow-escape-sequences")
    except subprocess.CalledProcessError:
        return gh("api", path)


def pages(path):
    for page in json.loads(gh("api", path, "--paginate", "--slurp")):
        yield from page["jobs"] if isinstance(page, dict) else page


def failures(log):
    # Strip runner timestamps and terminal colours before matching the three summaries.
    lines = re.sub(r"\x1b\[[0-9;]*m", "", log).splitlines()
    recorded = [json.loads(match[1]) for line in lines
                if (match := re.fullmatch(r'(?:\d{4}-\d\d-\d\dT\S+ )?Failed test (".*")', line))]
    if recorded:
        yield from recorded
        return
    for line in lines:
        line = re.sub(r"^\d{4}-\d\d-\d\dT\S+ ", "", line).strip()
        match = re.match(r"(?:FAIL|TIMEOUT|ABORT|SIG[A-Z]+|LEAK)\s+\[[^]]+\]\s+(?:\(\s*\d+/\s*\d+\)\s+)?(.+)", line)
        if match:
            yield match[1]
        elif match := re.match(r"FAIL\s+(.+\.test\.tsx? > .+)", line):
            yield match[1]
        elif match := re.match(r"\d+\) (\[.+?\] › .+?):\d+:\d+( › .+?)(?: ─+)?$", line):
            yield match[1] + match[2]


def failed_jobs(jobs, attempt, weekly):
    def at(number):
        return pages(f"{jobs}/{number}/jobs?per_page=100")

    if weekly:
        for job in at(attempt):
            if job["conclusion"] == "failure":
                yield attempt, job, None
        return

    # A partial rerun can omit a job. Follow each passing job back to its last
    # success, retaining distinct failures from every intervening attempt.
    passed = {job["name"]: attempt for job in at(attempt) if job["conclusion"] == "success"}
    for number in reversed(range(1, attempt)):
        previous = list(at(number))
        # Retrying just the reporter must still file the issues it couldn't write.
        retry_report = any(job["name"] == "reruns" and job["conclusion"] == "failure"
                           for job in previous)
        for job in previous:
            name = job["name"]
            if job["conclusion"] == "success":
                if retry_report:
                    passed[name] = number
                else:
                    passed.pop(name, None)
            elif name != "reruns" and name in passed and job["conclusion"] == "failure":
                yield number, job, passed[name]


def title(name):
    label = f"Unsteady test: {name}"
    if len(label) <= 250:
        return label
    return label[:230] + "… " + hashlib.sha256(name.encode()).hexdigest()[:12]


def report(weekly):
    repo = os.environ["GITHUB_REPOSITORY"]
    run = os.environ["GITHUB_RUN_ID"]
    attempt = int(os.environ["GITHUB_RUN_ATTEMPT"])
    api = f"repos/{repo}/actions"
    url = f"{os.environ['GITHUB_SERVER_URL']}/{repo}/actions/runs/{run}/attempts"
    jobs = f"{api}/runs/{run}/attempts"
    names = {}
    unidentified = []
    for number, job, passing in failed_jobs(jobs, attempt, weekly):
        # The browser summary only combines shard results. The shards have the logs.
        if job["name"] == "browser":
            continue
        found = set(failures(job_log(f"{api}/jobs/{job['id']}/logs")))
        if not found:
            unidentified.append(job["id"])
        for name in found:
            names.setdefault(name, set()).add((number, passing))
    if names:
        write_issues(repo, names, weekly, url, attempt)
    if unidentified:
        raise RuntimeError(f"No failing test in the results or logs for jobs {unidentified}")


def write_issues(repo, names, weekly, url, attempt):
    opened = {issue["title"]: issue["number"]
              for issue in pages(f"repos/{repo}/issues?state=open&per_page=100")
              if "pull_request" not in issue}
    for name, attempts in sorted(names.items()):
        evidence = f"[Weekly run]({url}/{attempt})" if weekly else " · ".join([
            *(f"[Failed attempt {number}]({url}/{number})" for number, _ in sorted(attempts)),
            *(f"[Passing rerun]({url}/{number})" for number in sorted({p for _, p in attempts})),
        ])
        label = title(name)
        body = f"Test\n\n    {name}\n\n{evidence}"
        if label in opened:
            gh("issue", "comment", str(opened[label]), "--body", body)
        else:
            gh("issue", "create", "--title", label, "--body", body)


if __name__ == "__main__":
    if sys.argv[1] == "record":
        record_failures(Path(sys.argv[2]))
    else:
        report(sys.argv[1] == "weekly")
