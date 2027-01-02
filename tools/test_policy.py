"""Check test waits and skips in the formatted Rust and web sources."""

import functools
from collections import Counter
from pathlib import Path
import re
import subprocess
import sys


@functools.cache
def open_issue(number):
    state = subprocess.check_output(
        ["gh", "api", f"repos/{{owner}}/{{repo}}/issues/{number}", "--jq",
         "select(.pull_request == null) | .state"], text=True)
    return state.strip() == "open"


def justified_skip(reason):
    if reason.startswith('#[ignore = "needs the services"]'):
        return True
    # Manual commands need local inputs or write fixtures. They aren't disabled checks.
    if reason.startswith(('#[ignore = "reads this machine\'s ', '#[ignore = "`just record` runs it on ',
                          '#[ignore = "rewrites the committed fixture files"')):
        return True
    return any(open_issue(number) for number in re.findall(r"#([1-9]\d*)\b", reason))


def violations(path, source):
    rust = path.suffix == ".rs"
    timers = r"sleep" if rust else r"sleep|delay|setTimeout|waitForTimeout"
    if not re.search(timers + (r"|ignore" if rust else r"|skip|fixme|retr(?:y|ies)"), source):
        return
    # Match calls, including renamed imports in a test helper or macro body.
    aliases = re.findall(rf"\b(?:{timers})\s+as\s+(\w+)", source)
    calls = re.compile(rf"\b(?:{'|'.join([timers, *aliases])})\s*\(")
    file_is_test = ("tests" in path.parts or "browser" in path.parts or "stored_tests" in path.parts
                    or path.stem in {"test_util", "tests", "stored_tests"} or path.stem.startswith("test-")
                    or (rust and "#![cfg(test)]" in source)
                    or bool(re.search(r"\.(test|spec|browser)\.[jt]sx?$", path.name)))
    if not rust and file_is_test:
        # Query clients have their own retry setting. Match the runner's options only.
        for match in re.finditer(r"""\b(?:test|it|describe)(?:\.\w+)*\(\s*(?:["'`][^"'\n`]*["'`]\s*,\s*)?"""
                                 r"\{[^{}]*?\bretr(?:y|ies)\s*:\s*(?!0\b)\S", source):
            yield source.count("\n", 0, match.start()) + 1, "run each test once"
    # A paused clock skips Tokio's sleep, also under the name a `use` gives it.
    paused_sleep = r"\btokio::time::sleep\s*\("
    if re.search(r"\buse tokio::time::(?:\{[^}]*\b)?sleep\b(?! as)", source):
        paused_sleep += r"|(?<!:)\bsleep\s*\("
    scope = paused = None
    marked = False
    previous = ""
    for number, line in enumerate(source.splitlines(), 1):
        code = line.strip()
        if code.startswith("// oxlint-disable-next-line "):
            continue
        if not code or code.startswith("//"):
            previous = code
            continue
        # A fixture string or trailing comment can itself contain example code.
        statement = re.sub(r'"(?:\\.|[^"\\])*"|//.*' if rust else
                           r'''"(?:\\.|[^"\\])*"|'(?:\\.|[^'\\])*'|//.*''', "", code)
        indent = len(line) - len(line.lstrip())
        if rust:
            if code.startswith("}"):
                if scope is not None and indent <= scope:
                    scope = None
                if paused is not None and indent <= paused:
                    paused = None
            if re.match(r"#\[(?:cfg\(test\)|(?:tokio::)?test\b)", code):
                marked = True
            if marked and (not code.startswith("#") or re.search(r"\]\s*(?:async )?fn ", code)):
                if scope is None and re.search(r"\b(?:mod|fn|impl)\b", code) and not code.endswith(";"):
                    scope = indent
                marked = False
            if re.search(r"start_paused(?:\s*=\s*true|\(true\))", code):
                paused = indent
            skip = re.search(r"#\s*\[\s*ignore\b", statement)
            # SQL sleep() holds a database query open. Only the Rust caller can block here.
            wait = (calls.search(statement)
                    and not re.search(r"\bSELECT (?:throwIf\()?sleep\(\d+\)", code)
                    and (paused is None or "thread::" in statement or not re.search(paused_sleep, statement)))
        else:
            skip = file_is_test and re.search(r"\b(?:describe|it|test)(?:\.\w+)*\.(?:skip|skipIf|fixme)\s*[.(]", statement)
            wait = calls.search(statement) and not re.search(r"""\bdelay\(["']infinite["']\)""", code)
        if skip and not justified_skip(code + " " + previous):
            yield number, "name an open issue (#123) or the services this test needs"
        if (file_is_test or scope is not None) and wait and not re.fullmatch(r"// test-wait: \S.*", previous):
            yield number, "wait for the event instead of sleeping"
        if scope == indent and code.endswith("}") and "fn " in code:
            scope = paused = None
        previous = ""


def check_timing(path, source):
    # A comment documents why time matters. It cannot authorize another timer.
    if "// test-wait:" not in source:
        return
    approved = Counter(Path(__file__).with_name("timed-tests.txt").read_text().splitlines())
    lines = source.splitlines()
    for index, line in enumerate(lines):
        if not line.strip().startswith("// test-wait:"):
            continue
        reason = line.strip().removeprefix("// test-wait: ")
        statement = next((s.strip() for s in lines[index + 1:] if not s.strip().startswith("//")), "")
        entry = f"{path} | {reason} | {statement}"
        approved[entry] -= 1
        if approved[entry] < 0:
            yield index + 1, "a test-wait comment cannot excuse a new sleep"


def main():
    failed = False
    for path in map(Path, sys.argv[1:]):
        source = path.read_text()
        for line, message in [*violations(path, source), *check_timing(path, source)]:
            print(f"{path}:{line}: {message}", file=sys.stderr)
            failed = True
    return failed


if __name__ == "__main__":
    raise SystemExit(main())
