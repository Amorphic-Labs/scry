"""Report a completed price comparison using only its run URL."""

import json
import os
import subprocess


def alert(title, body):
    path = f"repos/{os.environ['GH_REPO']}/issues?state=open&per_page=100"
    pages = json.loads(subprocess.check_output(["gh", "api", path, "--paginate", "--slurp"]))
    for page in pages:
        for issue in page:
            if "pull_request" not in issue and issue["title"] == title:
                subprocess.run(["gh", "issue", "comment", str(issue["number"]), "--body", body], check=True)
                return
    subprocess.run(["gh", "issue", "create", "--title", title, "--body", body], check=True)


if __name__ == "__main__":
    alert("Review model price differences",
          f"The [daily comparison]({os.environ['RUN_URL']}) found missing or changed rates. "
          "Run `just check-prices` for the list. Check each rate against the maker's price page "
          "and record its source and read date in `crates/count/prices/supplement.toml`.")
