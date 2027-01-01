"""Records scripted sessions of one version of a harness: `record.py <harness> <version>`.

It installs the version into target/recorder/ without running the package's scripts, plays every
scenario of play.py in a sandbox of its own and keeps the session files, with the replies the
stand-in sent, in target/recordings/<harness>/<version>/<scenario>/, and for a person to read,
what the harness asked and drew. `latest` is npm's newest.

The sandbox has no network but its own loopback, an empty home, and of this machine only /usr,
read-only. So the harness can reach nothing but the stand-in, and sees no login or setting.
"""

import json
import shutil
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor
from datetime import UTC, datetime
from pathlib import Path

from play import SCENARIOS

TOOLS = Path(__file__).resolve().parent
TARGET = TOOLS.parent.parent / "target"
# Each harness's npm package, and its program in the package for this machine's platform.
PACKAGES = {
    "claude-code": ("@anthropic-ai/claude-code", "@anthropic-ai/claude-code-linux-*/claude"),
    "codex": ("@openai/codex", "@openai/codex-linux-*/vendor/*/bin/codex"),
}
SYSTEM = ["--tmpfs", "/", "--ro-bind", "/usr", "/usr", "--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"]
for folder in ("bin", "sbin", "lib", "lib64"):
    SYSTEM += ["--symlink", f"usr/{folder}", f"/{folder}"]


def output(*command):
    return subprocess.run(command, check=True, capture_output=True, text=True).stdout.strip()


def install(harness, version):
    """The folder the version is installed in, and its program's path under that."""
    package, program = PACKAGES[harness]
    folder = TARGET / "recorder" / harness / version
    subprocess.run(
        ["npm", "install", "--prefix", folder, "--ignore-scripts", "--no-audit", "--no-fund", f"{package}@{version}"],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    [found] = folder.glob(f"node_modules/{program}")
    return folder, found.relative_to(folder)


def play(harness, folder, program, scenario, out):
    out.mkdir(parents=True)
    sandbox = ["bwrap", *SYSTEM, "--unshare-all", "--hostname", "demo", "--die-with-parent", "--new-session", "--clearenv"]
    files = ["--dir", "/agent", "--dir", "/work/demo", "--ro-bind", folder, "/opt/harness", "--ro-bind", TOOLS, "/opt/recorder", "--bind", out, "/out"]
    command = ["/usr/bin/python3", "-B", "/opt/recorder/play.py", harness, f"/opt/harness/{program}", scenario]
    return subprocess.run([*sandbox, *files, *command], capture_output=True, text=True, timeout=300)


def main():
    harness, version = sys.argv[1:]
    if version == "latest":
        version = output("npm", "view", PACKAGES[harness][0], "version")
    folder, program = install(harness, version)
    recording = TARGET / "recordings" / harness / version
    shutil.rmtree(recording.parent, ignore_errors=True)
    with ThreadPoolExecutor(4) as pool:
        plays = [(name, pool.submit(play, harness, folder, program, name, recording / name.replace("_", "-"))) for name in SCENARIOS]
    failed = [(name, run.result()) for name, run in plays if run.result().returncode]
    for name, run in failed:
        print(f"{harness} {version} {name}: {run.stderr.strip()[-3000:]}", file=sys.stderr)
    date = datetime.now(UTC).date().isoformat()
    (recording / "recording.json").write_text(json.dumps({"harness": harness, "version": version, "date": date}) + "\n")
    print(f"{harness} {version}: recorded {len(plays) - len(failed)} of {len(plays)} scenarios in {recording}")
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
