"""Check that errors carry their facts in fields: crates/STYLE.md, "Errors" 10 and 11.

Two things are refused, both outside tests:

1. In a command (crates/cli/src), an error made from a text, such as
   `bail!("port {port} is taken")`. Its port is lost as data and it has no next step.
2. In any crate, a decision by an error's text, such as
   `error.to_string().contains("denied")`. It breaks when somebody rewords the message.
"""

from pathlib import Path
import re
import sys

JOINED = """an error made from a text. Give it a type and a next step instead:
    #[derive(Debug, thiserror::Error)]
    #[error("port {port} is taken")]
    struct TakenPortError { port: u16 }
    bail!(Failure::of(TakenPortError { port }, Next::run("free it, then run ", "scry up", "")));
  A failed step on a file is `.at("cannot read", &path)?`. See crates/STYLE.md, Errors 10."""
DECIDED = """a decision by an error's text. Ask the error's type instead:
    error.downcast_ref::<io::Error>().is_some_and(|e| e.kind() == ErrorKind::NotFound)
  See crates/STYLE.md, Errors 11."""

TEXT = r'(?:format!\(\s*)?r?#*"'
MADE = re.compile(
    rf"\b(?:bail|anyhow)!\(\s*{TEXT}"
    rf"|\.(?:with_)?context\(\s*(?:\|\|\s*\{{?\s*)?format!"
    r"|\banyhow::Error::msg\(")
ENSURE = re.compile(r"\bensure!\(")
# An error by the names the code gives one: `error`, `e`, `read_error`, `cause`.
ERROR = r"\b(?:(?:\w+_)?err(?:or)?|e|cause|source)\b"
SHOWN = rf'(?:{ERROR}(?:\(\))?\s*\.to_string\(\)|format!\(\s*"\{{{ERROR}:?#?\??\}}"\s*\))'
ASKED = r"\s*\.(?:contains|starts_with|ends_with|find|matches|strip_prefix|eq|split\w*)\("
DECISION = rf"(?:\s*\.(?:as_str|to_lowercase|to_ascii_lowercase)\(\))*(?:{ASKED}|\s*[!=]=)"
DIRECT = re.compile(rf"{SHOWN}{DECISION}"
                    rf"|\bmatch\s+{SHOWN}|[!=]=\s*{SHOWN}")
KEPT = re.compile(rf"\blet\s+(\w+)(?:\s*:[^=;]+)?\s*=\s*&?{SHOWN}[^;]*;")


def production(path, source):
    """`source` without its tests and comments, each line still on its own number."""
    parts = {*path.parts, path.stem}
    if any(part in {"tests", "benches", "test_util"} or part.endswith("_tests") for part in parts):
        return ""
    source = re.split(r"^#\[cfg\(test\)\]\nmod \w+ \{", source, maxsplit=1, flags=re.M)[0]
    return re.sub(r'("(?:[^"\\\n]|\\.)*")|//.*', r"\1", source)


def message_is_text(arguments):
    """Whether `ensure!`'s second argument, at the start of `arguments`' rest, is a text."""
    depth = 0
    for token in re.finditer(r'"(?:[^"\\]|\\.)*"|[][(){},]', arguments):
        char = token[0]
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth < 0:
                return True  # With no message it says only which condition failed.
        elif char == "," and depth == 0:
            return bool(re.match(rf"\s*(?:{TEXT}|\))", arguments[token.end():]))
    return False


def violations(path, source):
    code = production(path, source)
    found = []
    if path.as_posix().startswith("crates/cli/src/"):
        found += [(match.start(), JOINED) for match in MADE.finditer(code)]
        found += [(match.start(), JOINED) for match in ENSURE.finditer(code)
                  if message_is_text(code[match.end():])]
    found += [(match.start(), DECIDED) for match in DIRECT.finditer(code)]
    for match in KEPT.finditer(code):
        # To the end of the function that keeps the text.
        rest = re.split(r"^ {0,4}\}$", code[match.end():], maxsplit=1, flags=re.M)[0]
        if re.search(rf"\b{match[1]}{DECISION}|\bmatch\s+&?{match[1]}\b", rest):
            found.append((match.start(), DECIDED))
    for start, message in sorted(found):
        yield code.count("\n", 0, start) + 1, message


def main():
    failed = False
    for path in map(Path, sys.argv[1:]):
        for line, message in violations(path, path.read_text()):
            print(f"{path}:{line}: {message}", file=sys.stderr)
            failed = True
    return failed


if __name__ == "__main__":
    raise SystemExit(main())
