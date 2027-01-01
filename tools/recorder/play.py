"""Plays one scenario in a real terminal: `play.py <harness> <binary> <scenario>`.

`record.py` runs it in a sandbox whose only network is its own loopback, with an empty home at
/agent and the stand-in's logs in /out.
"""

import json
import os
import pty
import re
import shutil
import signal
import subprocess
import sys
import termios
import threading
import time
from pathlib import Path

from stand_in import PORT, StandIn

HOME, WORK, OUT = Path("/agent"), Path("/work/demo"), Path("/out")
# Cursor moves, colours and window titles, which a terminal program draws its words between.
ESCAPES = re.compile(r"\x1b(?:\[[0-9;?<>=]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_=>]|\([A-Z0-9])|\s")
ENTER, ESCAPE = "\r", "\x1b"


class Terminal:
    """A program in a terminal of its own, whose screen text is kept without spaces."""

    def __init__(self, command, env):
        master, slave = pty.openpty()
        termios.tcsetwinsize(slave, (50, 160))
        self.master = master
        self.raw = ""
        self.process = subprocess.Popen(command, cwd=WORK, env=env, stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        os.close(slave)
        threading.Thread(target=self.read, daemon=True).start()

    def read(self):
        try:
            while chunk := os.read(self.master, 65536):
                self.raw += chunk.decode(errors="replace")
        except OSError:
            pass  # The program closed the terminal.

    def screen(self, start=0):
        return ESCAPES.sub("", self.raw[start:])

    def wait_for(self, *words, start=0, limit=60):
        """Waits until the program has drawn one of `words` after `start`."""
        wanted = [re.sub(r"\s", "", word) for word in words]
        deadline = time.monotonic() + limit
        while not any(word in self.screen(start) for word in wanted):
            if time.monotonic() > deadline or self.process.poll() is not None:
                sys.exit(f"the terminal never showed {words}; it ends in: {self.screen()[-1500:]}")
            time.sleep(0.1)

    def press(self, keys):
        os.write(self.master, keys.encode())
        time.sleep(0.3)


class Player:
    def __init__(self, harness, binary, stand_in):
        self.harness, self.binary, self.stand_in = harness, binary, stand_in
        self.terminal = None

    def wait_until(self, is_done, problem, limit=120):
        deadline = time.monotonic() + limit
        while not is_done():
            if time.monotonic() > deadline:
                sys.exit(f"{problem}; the terminal ends in: {self.terminal.screen()[-1500:]}")
            time.sleep(0.1)

    def settle(self, quiet=2.0):
        """Waits until nothing was asked of the stand-in and no session file has changed for `quiet`
        seconds."""
        seen, since = None, time.monotonic()

        def is_quiet():
            nonlocal seen, since
            now = (len(self.stand_in.replies), [(path, path.stat().st_size) for path in self.harness.session_files()])
            if now != seen:
                seen, since = now, time.monotonic()
            return time.monotonic() - since > quiet

        self.wait_until(is_quiet, "the session never settled")

    def start(self, *args):
        self.terminal = Terminal([self.binary, *self.harness.ARGS, *args], self.harness.ENV)
        self.terminal.wait_for(*self.harness.READY)
        time.sleep(1)

    def enter(self, text, served):
        """Enters `text` until the stand-in gets its request, which it counts under `served`: on a
        busy machine a harness can take an Enter for part of the text, or drop it while it starts."""
        self.terminal.press(text)
        time.sleep(1)
        pressed = None

        def is_taken():
            nonlocal pressed
            if self.stand_in.served[served]:
                return True
            if pressed is None or time.monotonic() - pressed > 10:
                self.terminal.press(ENTER)
                pressed = time.monotonic()
            return False

        self.wait_until(is_taken, f"{text!r} was never asked")

    def ask(self, prompt, *helper_prompts):
        """Asks and waits for the whole script, a helper's too, since a tool can run for seconds
        while nothing else shows."""
        self.enter(prompt, prompt)
        for asked in (prompt, *helper_prompts):
            wanted = len(self.harness.SCRIPTS[asked])
            self.wait_until(lambda: self.stand_in.served[asked] >= wanted, f"{asked!r} got fewer than {wanted} replies")
        self.settle()

    def start_story(self):
        """Asks for a reply that stops in the middle, and waits until it has."""
        self.enter("Write a long story.", "Write a long story.")
        self.wait_until(self.stand_in.stalled.is_set, "the story never began")
        time.sleep(1)

    def leave(self):
        self.terminal.press("\x03")
        self.terminal.press("\x03")
        try:
            self.terminal.process.wait(15)
        except subprocess.TimeoutExpired:
            self.kill()

    def kill(self):
        os.killpg(self.terminal.process.pid, signal.SIGKILL)
        self.terminal.process.wait()

    def run(self, *args):
        """Runs the harness without a terminal, as a script does."""
        subprocess.run([self.binary, *args], cwd=WORK, env=self.harness.ENV, stdin=subprocess.DEVNULL, check=True, timeout=120)

    def sessions(self):
        """The ids of the sessions recorded so far."""
        return {self.harness.session_id(path) for path in self.harness.session_files()}

    def session(self):
        """The id of the one session recorded so far."""
        [only] = self.sessions()
        return only

    def check(self, is_so, problem):
        """Fails the scenario when what it is named for didn't happen: the harness's next version may
        read a key or an option otherwise, and a recording of something else would still be read."""
        if not is_so:
            sys.exit(f"{problem}; the terminal ends in: {self.terminal.screen()[-1500:] if self.terminal else ''}")


class ClaudeCode:
    ROOT = HOME / ".claude"
    ENV = {
        "HOME": str(HOME), "PATH": "/usr/bin:/bin", "TERM": "xterm-256color", "LANG": "C.UTF-8",
        "ANTHROPIC_BASE_URL": f"http://127.0.0.1:{PORT}", "ANTHROPIC_API_KEY": "stand-in",
        "CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC": "1", "DISABLE_AUTOUPDATER": "1",
    }  # fmt: skip
    ARGS = ["--model", "claude-haiku-5-5"]
    READY = ["❯"]
    ASKS = ["Do you want to"]
    ASK_FIRST = ["--permission-mode", "default"]
    NO_QUESTIONS = ["--permission-mode", "bypassPermissions"]
    COMPACTED = '"compact_boundary"'

    @staticmethod
    def prepare():
        """Answers the questions of a first start, which no session file records."""
        (HOME / ".claude.json").write_text(json.dumps({
            "hasCompletedOnboarding": True, "theme": "dark", "bypassPermissionsModeAccepted": True,
            "customApiKeyResponses": {"approved": ["stand-in"], "rejected": []},
            "projects": {str(WORK): {"hasTrustDialogAccepted": True, "hasCompletedProjectOnboarding": True}},
        }))  # fmt: skip

    @staticmethod
    def session_files():
        return sorted((ClaudeCode.ROOT / "projects").rglob("*.jsonl"))

    @staticmethod
    def session_id(path):
        return path.relative_to(ClaudeCode.ROOT).parts[2].removesuffix(".jsonl")

    @staticmethod
    def resume(session):
        return ["--resume", session]

    @staticmethod
    def fork(session):
        return ["--resume", session, "--fork-session"]

    @staticmethod
    def script(prompt, session=None):
        """A fork when it goes on from `session`, whose copied lines don't name it."""
        return ["-p", prompt, *ClaudeCode.ARGS, *(ClaudeCode.fork(session) if session else [])]

    bash = staticmethod(lambda command: ("Bash", {"command": command, "description": "Run a demo command"}))
    SCRIPTS = {
        "Add a greeting.": [{"thinking": "A short file will do.", "text": "I added the greeting."}],
        "Make it kinder.": [{"text": "It is kinder now."}],
        "Run the tests.": [
            {"text": "I will run both.", "tools": [bash("echo passed"), bash("echo failed >&2; exit 1")]},
            {"tools": [("Write", {"file_path": str(WORK / "greeting.txt"), "content": "Hello.\n"})]},
            {"tools": [("Edit", {"file_path": str(WORK / "greeting.txt"), "old_string": "Hello.", "new_string": "Hello there."})]},
            {"text": "One test passes and one fails."},
        ],
        "Ask a helper.": [
            {"tools": [("Agent", {"description": "Find the greeting", "prompt": "Find the greeting.", "subagent_type": "general-purpose", "run_in_background": False})]},
            {"text": "The helper found it."},
        ],
        "Find the greeting.": [{"tools": [bash("echo found")]}, {"text": "It is in greeting.txt."}],
        "Make a folder.": [{"tools": [bash("mkdir folder")]}, {"text": "The folder is there."}],
        "Make another folder.": [{"tools": [bash("mkdir another")]}, {"text": "I left it out."}],
        "Write a long story.": [{"text": "Once upon a time", "stall": True}],
        "Try twice.": [{"status": 529, "text": "The second try worked."}],
    }


class Codex:
    ROOT = HOME / ".codex"
    ENV = {"HOME": str(HOME), "PATH": "/usr/bin:/bin", "TERM": "xterm-256color", "LANG": "C.UTF-8"}
    ARGS = []
    READY = ["›"]
    ASKS = ["Would you like to"]
    ASK_FIRST = ["--ask-for-approval", "on-request", "--sandbox", "read-only"]
    NO_QUESTIONS = ["--dangerously-bypass-approvals-and-sandbox"]
    COMPACTED = '"type":"compacted"'

    @staticmethod
    def prepare():
        Codex.ROOT.mkdir()
        (Codex.ROOT / "auth.json").write_text(json.dumps({"auth_mode": "apikey", "OPENAI_API_KEY": "stand-in"}))
        (Codex.ROOT / "config.toml").write_text(f"""
model = "gpt-6-luna"
openai_base_url = "http://127.0.0.1:{PORT}/v1"
check_for_update_on_startup = false

# The background server copies the whole program into the home folder.
[features]
daemon_auto_start = false

[projects."{WORK}"]
trust_level = "trusted"
""")

    @staticmethod
    def session_files():
        return sorted((Codex.ROOT / "sessions").rglob("rollout-*.jsonl"))

    @staticmethod
    def session_id(path):
        return path.stem[-36:]

    @staticmethod
    def resume(session):
        return ["resume", session]

    @staticmethod
    def fork(session):
        return ["fork", session]

    @staticmethod
    def script(prompt, session=None):
        return ["exec", *(["resume", session] if session else []), "--skip-git-repo-check", prompt]

    # The model calls its tools from JavaScript that the `exec` tool runs.
    shell = staticmethod(lambda command, **more: ("exec", f"text((await tools.exec_command({json.dumps({'cmd': command, **more})})).output)"))
    ASKING = {"sandbox_permissions": "require_escalated", "justification": "May I make it?"}
    PATCH = "*** Begin Patch\n*** Add File: greeting.txt\n+Hello.\n*** End Patch"
    SCRIPTS = {
        "Add a greeting.": [{"thinking": "A short file will do.", "text": "I added the greeting."}],
        "Make it kinder.": [{"text": "It is kinder now."}],
        "Run the tests.": [
            {"text": "I will run both.", "tools": [shell("echo passed"), shell("echo failed >&2; exit 1")]},
            {"tools": [("exec", f"text(await tools.apply_patch({json.dumps(PATCH)}))")]},
            {"text": "One test passes and one fails."},
        ],
        "Ask a helper.": [
            {"tools": [("collaboration.spawn_agent", {"task_name": "find_greeting", "message": "Find the greeting."})]},
            {"tools": [("collaboration.wait_agent", {})]},
            {"text": "The helper found it."},
        ],
        "Find the greeting.": [{"tools": [shell("echo found")]}, {"text": "It is in greeting.txt."}],
        "Make a folder.": [{"tools": [shell("mkdir folder", **ASKING)]}, {"text": "The folder is there."}],
        "Make another folder.": [{"tools": [shell("mkdir another", **ASKING)]}, {"text": "I left it out."}],
        "Write a long story.": [{"text": "Once upon a time", "stall": True}],
        "Try twice.": [{"status": 503, "text": "The second try worked."}],
    }


SCENARIOS = {}


def scenario(play):
    SCENARIOS[play.__name__] = play
    return play


@scenario
def reply(player):
    player.start()
    player.ask("Add a greeting.")
    player.ask("Make it kinder.")
    player.leave()


@scenario
def tools(player):
    player.start(*player.harness.NO_QUESTIONS)
    player.ask("Run the tests.")
    player.leave()
    player.check((WORK / "greeting.txt").exists(), "the file tool wrote no file")


@scenario
def subagent(player):
    player.start(*player.harness.NO_QUESTIONS)
    player.ask("Ask a helper.", "Find the greeting.")
    player.leave()
    player.check(len(player.harness.session_files()) == 2, "the helper has no file of its own")


@scenario
def resume(player):
    player.start()
    player.ask("Add a greeting.")
    player.leave()
    player.start(*player.harness.resume(player.session()))
    player.ask("Make it kinder.")
    player.leave()
    player.check(len(player.sessions()) == 1, "the resumed session became another one")


@scenario
def fork(player):
    player.start()
    player.ask("Add a greeting.")
    player.leave()
    player.start(*player.harness.fork(player.session()))
    player.ask("Make it kinder.")
    player.leave()
    player.check(len(player.sessions()) == 2, "the fork is no session of its own")


@scenario
def script(player):
    """Two runs without a terminal, the second going on from the first."""
    for prompt, goes_on in [("Add a greeting.", False), ("Make it kinder.", True)]:
        player.run(*player.harness.script(prompt, player.session() if goes_on else None))
        player.check(player.stand_in.served[prompt] == 1, f"{prompt!r} was never asked")


@scenario
def compaction(player):
    player.start()
    player.ask("Add a greeting.")
    player.enter("/compact", "compaction")
    player.settle()
    player.ask("Make it kinder.")
    player.leave()
    player.check(any(player.harness.COMPACTED in path.read_text() for path in player.harness.session_files()), "the session wasn't compacted")


@scenario
def permission(player):
    player.start(*player.harness.ASK_FIRST)
    for prompt, answer in [("Make a folder.", ENTER), ("Make another folder.", ESCAPE)]:
        drawn = len(player.terminal.raw)
        player.enter(prompt, prompt)
        player.terminal.wait_for(*player.harness.ASKS, start=drawn)
        time.sleep(1)  # A question ignores keys pressed the moment it appears.
        player.terminal.press(answer)
        if answer == ENTER:
            player.wait_until(lambda: player.stand_in.served[prompt] == 2, "the allowed command never ended")
        player.settle()
    player.leave()
    player.check((WORK / "folder").exists(), "the allowed command didn't run")
    player.check(not (WORK / "another").exists(), "the refused command ran")


@scenario
def interrupted(player):
    player.start()
    player.ask("Add a greeting.")
    player.start_story()
    player.terminal.press(ESCAPE)
    player.settle()
    player.ask("Make it kinder.")
    player.leave()


@scenario
def killed(player):
    player.start()
    player.ask("Add a greeting.")
    player.start_story()
    player.kill()
    player.stand_in.replies[-1]["is_recorded"] = False  # It died with the reply unwritten.


@scenario
def retry(player):
    player.start()
    player.ask("Try twice.")
    player.leave()


def main():
    name, binary, scenario_name = sys.argv[1:]
    harness = {"claude-code": ClaudeCode, "codex": Codex}[name]
    harness.prepare()
    (WORK / "README.md").write_text("A demo.\n")
    stand_in = StandIn(harness.SCRIPTS, OUT)
    threading.Thread(target=stand_in.serve_forever, daemon=True).start()
    player = Player(harness, binary, stand_in)
    try:
        SCENARIOS[scenario_name](player)
    finally:
        # For a person to read when a scenario fails; a recording keeps neither.
        (OUT / "screen.txt").write_text(player.terminal.raw if player.terminal else "")
    stand_in.write_replies()
    for path in harness.session_files():
        kept = OUT / path.relative_to(harness.ROOT)
        kept.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(path, kept)


if __name__ == "__main__":
    main()
