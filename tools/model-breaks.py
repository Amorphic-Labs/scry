"""Plays 1,000 random histories with each part of the rule broken. Run on a throwaway machine."""
import os
import pathlib
import re
import subprocess

FILE = pathlib.Path("crates/pipeline/src/replaced.rs")
LATER = ("log.timestamp.timestamp_nanos_opt().is_some_and(|at| u64::try_from(at).is_ok_and("
         "|at| at <= self.reading.closed.began_unix_nanos)) && ")
CASES = [
    ("the time isn't compared", "u64::try_from(at).is_ok_and(|at| at <= began)", "u64::try_from(at).is_ok_and(|at| true || at <= began)", 1),
    ("a text read later isn't compared", "earlier.is_ambiguous |= ", "earlier.is_ambiguous |= " + LATER, 2501),
    ("two texts at one place count as one", "earlier.is_ambiguous |= ", "earlier.is_ambiguous |= false && ", 2501),
    ("a wrong mark stays", "(true, _) if is_own => marks.removed.push(record.raw_ref),", "(true, _) if false && is_own => marks.removed.push(record.raw_ref),", 2501),
]
missed = []
for name, old, new, seed in CASES:
    text = FILE.read_text()
    assert text.count(old) == 1, name
    FILE.write_text(text.replace(old, new))
    env = dict(os.environ, SCRY_REWRITE_SEED=str(seed), SCRY_REWRITE_HISTORIES="1000", CARGO_BUILD_WARNINGS="warn")
    run = subprocess.run(["cargo", "test", "-p", "scry-agent", "--lib", "rewrites", "--", "--nocapture"],
                         env=env, capture_output=True, text=True)
    FILE.write_text(text)
    out = run.stdout + run.stderr
    seeds = re.findall(r"SCRY_REWRITE_SEED of each that failed: \[(.*)\]", out)
    kinds = sorted(set(re.findall(r"wrongly replaced|not replaced|replaced too early|not counted: \[\d", out)))
    print(name, "exit", run.returncode, "seeds", seeds, kinds, out[-600:] if "could not compile" in out else "", flush=True)
    if not seeds:
        missed.append(name)
print("not noticed:", missed)
