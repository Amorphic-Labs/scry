"""just other-counters [ccusage@VERSION|tokscale@VERSION|t3@VERSION|cchv@VERSION] on x86-64 Linux."""

import base64
import ctypes
import hashlib
import json
import os
import re
import secrets
import shutil
import struct
import subprocess
import sys
import tarfile
import tempfile
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from compare import compare

TIMEOUT_SECONDS = 90
HERE = Path(__file__).resolve().parent
TARGET = HERE.parents[1] / "target/counters"
PINS = HERE / "pins.json"
NPM = {"ccusage": "@ccusage/ccusage-linux-x64", "tokscale": "@tokscale/cli-linux-x64-gnu"}
RELEASE = "https://github.com/pingdotgg/t3code/releases/download"
CCHV = "https://github.com/jhlee0409/claude-code-history-viewer/releases/download"
SANDBOX = [
    "bwrap", "--unshare-all", "--hostname", "demo", "--new-session", "--die-with-parent", "--clearenv",
    "--ro-bind", "/usr", "/usr", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp",
    "--symlink", "usr/bin", "/bin", "--symlink", "usr/lib", "/lib", "--symlink", "usr/lib64", "/lib64",
    "--dir", "/demo", "--chdir", "/demo", "--setenv", "HOME", "/demo", "--setenv", "PATH", "/usr/bin",
    "--setenv", "TZ", "UTC", "--setenv", "RAYON_NUM_THREADS", "2", "--setenv", "DO_NOT_TRACK", "1",
]


def fetch(url):
    return subprocess.check_output(["curl", "-qfsSL", "--max-time", "90", url])


def update(pins, spec):
    reader, version = spec.split("@")
    if reader not in pins or not re.fullmatch(r"\d+\.\d+\.\d+", version):
        raise ValueError(__doc__)
    if reader == "t3":
        sums = fetch(f"{RELEASE}/v{version}/SHA256SUMS").decode()
        digest = next(line.split()[0] for line in sums.splitlines() if line.endswith(f" t3-{version}-linux-x64.tar.gz"))
    elif reader == "cchv":
        sums = fetch(f"{CCHV}/v{version}/CHECKSUMS.sha256").decode()
        digest = next(line.split()[0] for line in sums.splitlines() if line.endswith(" cchv-server-linux-x64.tar.gz"))
    else:
        digest = json.loads(fetch(f"https://registry.npmjs.org/{NPM[reader]}/{version}"))["dist"]["integrity"]
    pins[reader] = [version, digest]
    lines = [f'  "{name}": {json.dumps(pin)}' for name, pin in pins.items()]
    PINS.write_text("{\n" + ",\n".join(lines) + "\n}\n")


def install(reader, version, digest, destination):
    # Fetch only the npm platform binary. No install scripts or floating dependencies.
    if reader == "t3":
        url = f"{RELEASE}/v{version}/t3-{version}-linux-x64.tar.gz"
    elif reader == "cchv":
        url = f"{CCHV}/v{version}/cchv-server-linux-x64.tar.gz"
    else:
        package = NPM[reader]
        url = f"https://registry.npmjs.org/{package}/-/{package.split('/')[1]}-{version}.tgz"
    archive = TARGET / (f"cchv-{version}.tar.gz" if reader == "cchv" else url.split("/")[-1])
    if not archive.exists():
        archive.write_bytes(fetch(url))
    with archive.open("rb") as stream:
        if reader not in NPM:
            actual = hashlib.file_digest(stream, "sha256").hexdigest()
        else:
            actual = "sha512-" + base64.b64encode(hashlib.file_digest(stream, "sha512").digest()).decode()
        if actual != digest:
            raise ValueError(f"{reader} {version} integrity mismatch")
        stream.seek(0)
        with tarfile.open(fileobj=stream) as tar:
            if reader == "cchv":
                tar.extract("cchv-server", destination, filter="data")
                return destination
            if reader == "t3":
                tar.extractall(destination, filter="data")
                return destination / "t3-linux-x64"
            tar.extract(f"package/bin/{reader}", destination, filter="data")
            return destination / "package/bin"


def generate(groups):
    build = subprocess.check_output([
        "cargo", "test", "--locked", "-p", "scry-agent", "--lib", "--no-run", "--message-format=json-render-diagnostics",
    ])
    [binary] = [row["executable"] for row in map(json.loads, build.splitlines()) if row.get("executable")]
    subprocess.run([*SANDBOX, "--ro-bind", binary, "/test", "--bind", groups, "/out",
                    "--setenv", "TMPDIR", "/out", "--setenv", "SCRY_COUNTERS", "/out",
                    "/test", "compare_counters"], check=True)
    if not any(groups.iterdir()):
        raise RuntimeError("scry read nothing")


def run(reader, folder, root):
    args = [*SANDBOX, "--ro-bind", folder, "/reader", "--ro-bind", root, f"/demo/{root.name}"]
    if reader in ("t3", "cchv"):
        args += ["--ro-bind", HERE / f"{reader}.py", "/scan.py", "python3", "-B", "/scan.py"]
    elif reader == "ccusage":
        args += ["/reader/ccusage", root.name[1:], "session", "--offline", "--json"]
    else:
        args += ["/reader/tokscale", "sessions", "--offline", "--json"]
    # Keep reader stderr out of CI logs. It can contain a local pairing link.
    result = subprocess.run(args, stdin=subprocess.DEVNULL, capture_output=True, timeout=TIMEOUT_SECONDS, check=True)
    report = json.loads(result.stdout) if result.stdout.strip() else None
    if not report:
        raise RuntimeError(f"{reader} read nothing")
    return report


def scan(reader, folder, root):
    # Memory-mapped reads produce no IN_ACCESS. Track IN_OPEN for cchv-server and
    # still require the fresh control session in the response.
    libc = ctypes.CDLL(None, use_errno=True)
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        raise OSError(ctypes.get_errno(), "inotify_init1")
    try:
        watched = {}
        for path in root.rglob("*.jsonl*"):
            watch = libc.inotify_add_watch(fd, os.fsencode(path), 32 if reader == "cchv" else 1)
            if watch < 0:
                raise OSError(ctypes.get_errno(), path)
            watched[watch] = str(path.relative_to(root))
        report = run(reader, folder, root)
        try:
            events = os.read(fd, 65536)
        except BlockingIOError:
            events = b""
        files = {watched[watch] for watch, *_ in struct.iter_unpack("iIII", events)}
        if not files:
            raise RuntimeError(f"{reader} read nothing")
        return sorted(files), report
    finally:
        os.close(fd)


def read(reader, folder, root, control):
    # Even a cached answer can follow a file read. Give the control a fresh UUID suffix on
    # every invocation, then restore its name so the manifest and differences stay stable.
    original = Path(control).stem[-36:]
    fresh = original[:-12] + secrets.token_hex(6)
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        home = shutil.copytree(root, Path(tmp) / root.name)
        path = (home / control).rename(home / control.replace(original, fresh))
        path.write_bytes(path.read_bytes().replace(original.encode(), fresh.encode()))
        files, report = scan(reader, folder, home)
    if reader == "t3":
        sessions = report[1]["sessions"]
        if fresh not in sessions:
            raise ValueError("stale scan cache")
        sessions[sessions.index(fresh)] = original
    else:
        rows = report["sessions"]
        if not any(row["sessionId"].endswith(fresh) for row in rows):
            raise ValueError("no current control session")
        for row in rows:
            row["sessionId"] = row["sessionId"].replace(fresh, original)
    if str(path.relative_to(home)) not in files:
        raise ValueError("control not read")
    return [name.replace(fresh, original) for name in files], report


def prefixes(reader, folder, root, manifest):
    # Neither session report names individual requests. Measure each call's contribution by
    # growing the input through that reply and reading it again in a fresh sandbox.
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        partial = Path(tmp) / root.name
        for name in sorted(manifest["files"], key=lambda name: name != manifest["control"]):
            path = partial / name
            path.parent.mkdir(parents=True, exist_ok=True)
            lines = (root / name).read_bytes().splitlines(keepends=True)
            for call in manifest["calls"]:
                if call["file"] != name:
                    continue
                end = call["line"]
                # The rollout also gives the reply's running total on the following line.
                if b'"token_usage_record"' in lines[end - 1]:
                    end += 1
                path.write_bytes(b"".join(lines[:end]))
                yield read(reader, folder, partial, manifest["control"])[1]
            shutil.copyfile(root / name, path)


def collect(group, readers):
    manifest = json.loads((group / "manifest.json").read_text())
    root = group / (".codex" if group.name.startswith("codex") else ".claude")
    for reader, folder in readers.items():
        try:
            files, report = read(reader, folder, root, manifest["control"])
            steps = [] if reader == "t3" else list(prefixes(reader, folder, root, manifest))
        except (subprocess.SubprocessError, OSError, ValueError, LookupError, TypeError, AttributeError) as error:
            reason = type(error).__name__
            if isinstance(error, subprocess.CalledProcessError):
                reason += f" exit {error.returncode}"
            raise RuntimeError(f"{reader} {group.name} can't be read ({reason})") from None
        (group / f"{reader}.json").write_text(json.dumps([files, report, steps]))


def changes(listed, observed):
    return [f"+ {line}" for line in sorted(observed - listed)] + [
        f"- {line}" for line in sorted(listed - observed)
    ]


def check(groups, pins):
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    listed = {}
    for line in (HERE / "differences.txt").read_text().splitlines():
        if line and not line.startswith("#"):
            figures, reason = line.split(" | ")
            if not reason or figures in listed:
                raise ValueError(line)
            listed[figures] = reason
    observed = set()
    verdicts = []
    for group in sorted(groups.iterdir()):
        known = json.loads((group / "manifest.json").read_text())["known"]
        version = json.loads((group / "independent.json").read_text())["version"]
        if known:
            listed[f"scry {group.name} {known}"] = "The generated calls define the expected counts and owners."
        tools = {"scry": "scry", "independent": f"independent@{version}"}
        tools.update({reader: f"{reader}@{pin[0]}" for reader, pin in pins.items()})
        for reader, tool in tools.items():
            try:
                difference = compare(group, reader)
            except (ValueError, LookupError, TypeError, AttributeError, ArithmeticError) as error:
                raise RuntimeError(f"{reader} {group.name} can't be read ({type(error).__name__})") from None
            if difference:
                key = f"{tool} {group.name} {difference}"
                observed.add(key)
                verdicts.append({"counter": f"scry@{revision}" if reader == "scry" else tool,
                                 "group": group.name, "manifest/counter": difference,
                                 "correct": "manifest" if key in listed else "unreviewed",
                                 "reason": listed.get(key)})
    report = {"revision": revision, "differences": verdicts}
    (TARGET / "differences.json").write_text(json.dumps(report, indent=2) + "\n")
    delta = changes(set(listed), observed)
    for line in delta:
        print(ascii(line)[1:-1])
    print(f"{len(list(groups.iterdir()))} groups, {len(observed)} disagreements, {len(delta)} changes")
    return bool(delta)


def main():
    (TARGET / "differences.json").unlink(missing_ok=True)
    pins = json.loads(PINS.read_text())
    if pins.keys() != {*NPM, "t3", "cchv"}:
        raise ValueError("expected a pin for each reader")
    if len(sys.argv) > 1 and sys.argv[1]:
        update(pins, sys.argv[1])
    TARGET.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=TARGET) as tmp:
        readers = {reader: install(reader, *pin, Path(tmp) / reader) for reader, pin in pins.items()}
        groups = Path(tmp) / "groups"
        groups.mkdir()
        generate(groups)
        with ThreadPoolExecutor(4) as pool:
            list(pool.map(lambda group: collect(group, readers), sorted(groups.iterdir())))
        return check(groups, pins)


if __name__ == "__main__":
    sys.exit(main())
