"""Report a completed price comparison using only its run URL."""

from datetime import datetime, timezone
import json
import os
import subprocess


def alert(title, body):
    path = f"repos/{os.environ['GH_REPO']}/issues?state=all&per_page=100"
    pages = json.loads(subprocess.check_output(["gh", "api", path, "--paginate", "--slurp"]))
    today = datetime.now(timezone.utc).date().isoformat()
    closed = None
    for page in pages:
        for issue in page:
            if "pull_request" in issue or issue["title"] != title:
                continue
            number = str(issue["number"])
            if issue["state"] == "open":
                subprocess.run(["gh", "issue", "comment", number, "--body", body], check=True)
                return
            if issue["closed_at"].startswith(today):
                closed = number
    if closed:
        subprocess.run(["gh", "issue", "reopen", closed, "--comment", body], check=True)
    else:
        subprocess.run(["gh", "issue", "create", "--title", title, "--body", body], check=True)


if __name__ == "__main__":
    alert("Review model price differences",
          f"The [daily comparison]({os.environ['RUN_URL']}) found missing or changed rates. "
          "Run `just check-prices` for the list. Check each rate against the maker's price page "
          "and record its source and read date in `crates/count/prices/supplement.toml`.")
