"""Run inside the isolated home. Only its loopback connects the CLI and server."""

import json
import subprocess
import time
from datetime import datetime
from pathlib import Path

state = Path(".t3/userdata")
state.mkdir(parents=True)
instances = {
    driver: {"driver": driver, "enabled": True, "config": {}, "usageAccess": "allowed"}
    for driver in ("codex", "claudeAgent")
}
settings = {"providerInstances": instances, "usageHistoryRetentionDays": "unlimited"}
(state / "settings.json").write_text(json.dumps(settings))


def wait_for(path):
    deadline = time.monotonic() + 35
    while not path.exists():
        if server.poll() is not None or time.monotonic() >= deadline:
            raise RuntimeError(f"T3 Code did not write {path}")
        time.sleep(0.05)


# The server prints a pairing link on startup. Only the usage report leaves this sandbox.
started = time.time()
with subprocess.Popen(["/reader/t3", "serve", "--host", "127.0.0.1", "--port", "3773"],
                      stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) as server:
    try:
        wait_for(state / "server-runtime.json")
        report = json.loads(subprocess.check_output([
            "/reader/t3", "usage", "tokens", "--since", "2026-08-19", "--until", "2026-08-26",
        ], timeout=40))
        if report["accessRequests"] or any(source.get("refreshing") for source in report["sources"]):
            raise RuntimeError("T3 Code usage access or scan pending")
        if not report["buckets"] or not any(source["scannedFiles"] for source in report["sources"]):
            raise RuntimeError("T3 Code read nothing")
        cache_path = state / "usage-scan-cache-v23.json"
        wait_for(cache_path)
        cache = json.loads(cache_path.read_text())
        if report["contractVersion"] != 6 or cache["version"] != 23:
            raise ValueError("unexpected T3 Code report format")
        if datetime.fromisoformat(report["readAt"]).timestamp() < started:
            raise ValueError("stale T3 Code report")
        print(json.dumps([report, cache]))
    finally:
        server.terminate()
