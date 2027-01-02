"""Check the source and date recorded for every model in the price supplement."""

from datetime import date, datetime, timezone
import os
from pathlib import Path
import tomllib
from urllib.parse import urlsplit


MAKERS = {
    "claude": {"platform.claude.com"},
    "gpt": {"developers.openai.com"},
    "gemini": {"aistudio.google.com", "cloud.google.com"},
    "grok": {"docs.grok.com"},
}


def check(models, confirmed):
    if not models or not confirmed:
        raise ValueError("Confirm the supplement against the model makers' price pages before publishing.")
    for model in models:
        source = urlsplit(model["source"])
        hosts = MAKERS.get(model["id"].split("-")[0], set())
        if (source.scheme != "https" or source.netloc not in hosts or not source.path.strip("/")
                or date.fromisoformat(model["read_on"]) > datetime.now(timezone.utc).date()):
            raise ValueError(f"{model['id']} needs the maker's price page and the date it was checked")


if __name__ == "__main__":
    supplement = tomllib.loads(Path("crates/count/prices/supplement.toml").read_text())
    check(supplement["model"], os.environ.get("PRICES_CONFIRMED") == "true")
