"""Query cchv-server over loopback in the isolated home."""

import json
from pathlib import Path
import secrets
import socket
import subprocess
import time
from urllib.request import Request, urlopen

provider = "codex" if Path(".codex").is_dir() else "claude"
request = {
    "scope": {"kind": "all", "providers": [provider], "claude_path": "", "custom_claude_paths": []},
    "stats_mode": "billing_total",
    "intervals": [{"key": "history", "start_utc": 1787097600000, "end_utc": 1787875200000}],
}
token = secrets.token_hex(32)
query = Request("http://127.0.0.1:3773/api/get_usage_breakdown", json.dumps({"request": request}).encode(),
                {"Authorization": f"Bearer {token}", "Content-Type": "application/json"})
with subprocess.Popen(["/reader/cchv-server", "--serve", "--no-watch", "--host", "127.0.0.1",
                       "--port", "3773", "--token", token], stdout=subprocess.DEVNULL,
                      stderr=subprocess.DEVNULL) as server:
    try:
        deadline = time.monotonic() + 20
        while True:
            try:
                with socket.create_connection(("127.0.0.1", 3773), timeout=1):
                    break
            except ConnectionRefusedError:
                if server.poll() is not None or time.monotonic() >= deadline:
                    raise
                time.sleep(0.02)
        with urlopen(query, timeout=40) as response:
            report = json.load(response)
        [coverage] = report["coverage"]["providers"]
        if (coverage["id"] != provider or coverage["status"] != "scanned" or coverage["sessions_failed"]
                or report["session_remainder"]["session_count"]):
            raise RuntimeError("incomplete session report")
        sessions = [{"sessionId": row["ref"]["session_id"], "models": row["models"]}
                    for row in report["sessions"]]
        print(json.dumps({"sessions": sessions}))
    finally:
        # The home is disposable. An unresponsive server must not hold up Popen's wait.
        server.kill()
