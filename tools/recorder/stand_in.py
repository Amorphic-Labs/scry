"""A stand-in for the two APIs the harnesses call: Anthropic's Messages and OpenAI's Responses.

It answers scripted prompts with streamed replies whose token counts it chose, and keeps what it
sent, so a recording's totals are known without reading the recording.

A script maps a prompt to its replies, in order. The prompt's own text finds its script, and the
replies already in the request say which comes next, so a subagent, a resumed session and a retried
request each get the right one. A reply is a dict:

    thinking  text the model thinks first
    text      text it says
    tools     [(name, input)], calls it asks for; a string input is sent as it is
    status    an HTTP error, answered once before the reply itself
    stall     the stream stops in the middle and never ends

Any other request, such as one for a session's title, gets a short reply of kind `side`.
"""

import json
import threading
import time
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

PORT = 8080
# Claude Code reads a compaction's summary from this tag.
SIDE_TEXT = "<summary>The demo has a greeting and a test.</summary>"


def texts(content):
    """The text blocks of a message's content."""
    return [content] if isinstance(content, str) else [block.get("text", "") for block in content]


class StandIn(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, scripts, log_dir):
        super().__init__(("127.0.0.1", PORT), Handler)
        self.scripts = scripts
        self.log_dir = log_dir
        self.lock = threading.Lock()
        self.replies = []  # What was sent, in order, one line each of the recording's replies.jsonl.
        self.served = Counter()
        self.failed = set()
        self.stalled = threading.Event()

    def log(self, name, record):
        with self.lock, (self.log_dir / name).open("a") as out:
            out.write(json.dumps(record) + "\n")

    def write_replies(self):
        for reply in self.replies:
            self.log("replies.jsonl", reply)

    def scripted(self, turns):
        """The script's prompt and the next reply's index. `turns` is the request as (role, texts)
        pairs, one per prompt and one per reply."""
        for at in range(len(turns) - 1, -1, -1):
            role, said = turns[at]
            prompt = next((text.strip() for text in said if text.strip() in self.scripts), None)
            if role == "user" and prompt:
                return prompt, sum(role == "assistant" for role, _ in turns[at:])
        return None, 0


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *_):
        pass

    def do_GET(self):
        self.server.log("requests.jsonl", {"get": self.path})
        # Codex asks for a WebSocket first and goes on over HTTP when it is told to.
        self.answer(426 if self.headers.get("upgrade") else 404, {"error": {"type": "not_found_error", "message": "not in the stand-in"}})

    def do_HEAD(self):
        self.answer(200, {})

    def do_POST(self):
        body = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        path = self.path.partition("?")[0]
        self.server.log("requests.jsonl", {"post": path, "body": body})
        try:
            if path == "/v1/messages":
                self.reply(Messages(body))
            elif path == "/v1/responses":
                self.reply(Responses(body))
            elif path == "/v1/messages/count_tokens":
                self.answer(200, {"input_tokens": 10})
            else:
                self.answer(404, {"error": {"type": "not_found_error", "message": "not in the stand-in"}})
        except BrokenPipeError:
            pass  # The harness hung up, as it does when a turn is interrupted.

    def answer(self, status, body):
        payload = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def reply(self, api):
        server = self.server
        prompt, index = server.scripted(api.turns())
        kind, step = "side", {"text": SIDE_TEXT}
        if api.is_compaction():
            kind = "compaction"
        elif prompt:
            script = server.scripts[prompt]
            # A harness can go on by itself, as when a helper reports back.
            kind, step = "scripted", script[index] if index < len(script) else {"text": "That is all."}

        if "status" in step and (prompt, index) not in server.failed:
            server.failed.add((prompt, index))
            return self.answer(step["status"], {"type": "error", "error": {"type": "overloaded_error", "message": "try again"}})

        # Every count differs from every other reply's, so a wrong total names the reply behind it.
        with server.lock:
            number = len(server.replies) + 1
            tokens = {
                "input_uncached": 3 * number,
                "cache_read": 1000 + 7 * number,
                "cache_write_5m": 11 * number,
                "cache_write_1h": 13 * number if api.has_1h_cache else None,
                "output": 40 + number,
                "output_reasoning": 17 if "thinking" in step else 0,
            }
            said = step if kind == "scripted" else {}
            sent = {
                "kind": kind, "is_recorded": kind in api.recorded_kinds, "request_id": f"req_{number:04}", "model": api.model, "tokens": tokens,
                "text": said.get("text"), "tools": [name.rpartition(".")[2] for name, _ in said.get("tools", [])],
            }  # fmt: skip
            server.replies.append(sent)
            server.served[prompt if kind == "scripted" else kind] += 1

        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.send_header("request-id", sent["request_id"])
        self.end_headers()
        *events, end, completed = api.events(number, step, sent)
        self.send_events(events)
        if "stall" in step:
            sent |= {"kind": "cut"} | api.cut_reply(tokens)
            server.stalled.set()
            threading.Event().wait()
        self.send_events([end, *completed])

    def send_events(self, events):
        for event in events:
            self.wfile.write(f"event: {event['type']}\ndata: {json.dumps(event)}\n\n".encode())
            # As slow as a model, so a harness that writes each part as it comes does so.
            time.sleep(0.05)


class Messages:
    """One request to Anthropic's Messages API."""

    has_1h_cache = True
    # Claude Code writes no line for the call that names a session or sums one up for a compaction.
    # Only its own total (`cost-state`) holds their tokens, and the recordings' tests compare that
    # with every reply sent.
    recorded_kinds = ("scripted",)

    def __init__(self, body):
        self.model = body["model"]
        self.messages = body["messages"]

    def turns(self):
        return [(message["role"], texts(message["content"])) for message in self.messages]

    def is_compaction(self):
        return any("summary of the conversation" in text for text in texts(self.messages[-1]["content"]))

    @staticmethod
    def cut_reply(tokens):
        """A reply names its input when it starts, and its output only at its end."""
        return {"tokens": tokens | {"output": None, "output_reasoning": None}}

    def events(self, number, step, sent):
        """The reply's events, then a list of those that complete it. A stalled one also lacks the
        event before that list, which ends its last block."""
        tokens = sent["tokens"]

        def usage(output, thinking):
            cache = {"ephemeral_5m_input_tokens": tokens["cache_write_5m"], "ephemeral_1h_input_tokens": tokens["cache_write_1h"]}
            counts = {
                "input_tokens": tokens["input_uncached"],
                "cache_creation_input_tokens": sum(cache.values()),
                "cache_read_input_tokens": tokens["cache_read"],
                "cache_creation": cache,
                "output_tokens": output,
            }
            details = {"output_tokens_details": {"thinking_tokens": thinking}, "service_tier": "standard", "inference_geo": "global"}
            return counts | details | {"iterations": [counts | {"type": "message"}]}

        blocks = []
        if "thinking" in step:
            blocks.append(({"type": "thinking", "thinking": "", "signature": ""}, {"type": "thinking_delta", "thinking": step["thinking"]}))
        if "text" in step:
            blocks.append(({"type": "text", "text": ""}, {"type": "text_delta", "text": step["text"]}))
        for at, (name, value) in enumerate(step.get("tools", [])):
            call = {"type": "tool_use", "id": f"toolu_{number:04}{at:02}", "name": name, "input": {}}
            blocks.append((call, {"type": "input_json_delta", "partial_json": json.dumps(value)}))

        message = {
            "id": f"msg_{number:04}", "type": "message", "role": "assistant", "model": self.model, "content": [],
            "stop_reason": None, "stop_sequence": None, "usage": usage(1, 0),
        }  # fmt: skip
        events = [{"type": "message_start", "message": message}]
        for at, (start, delta) in enumerate(blocks):
            events.append({"type": "content_block_start", "index": at, "content_block": start})
            events.append({"type": "content_block_delta", "index": at, "delta": delta})
            if start["type"] == "thinking":
                events.append({"type": "content_block_delta", "index": at, "delta": {"type": "signature_delta", "signature": "c2lnbmVk"}})
            events.append({"type": "content_block_stop", "index": at})
        delta = {"stop_reason": "tool_use" if "tools" in step else "end_turn", "stop_sequence": None}
        last = {"type": "message_delta", "delta": delta, "usage": usage(tokens["output"], tokens["output_reasoning"])}
        return [*events, [last, {"type": "message_stop"}]]


class Responses:
    """One request to OpenAI's Responses API."""

    has_1h_cache = False
    # Codex writes nothing of the call that names a session, not even a total.
    recorded_kinds = ("scripted", "compaction")

    def __init__(self, body):
        self.model = body["model"]
        self.items = body["input"]

    def turns(self):
        """A reply's items follow each other, and a tool's result or a prompt ends them."""
        turns = []
        for item in self.items:
            kind = item.get("type", "message")
            if kind == "message" and item["role"] == "user":
                turns.append(("user", texts(item["content"])))
            elif kind == "agent_message":
                # Codex has the API seal what one agent tells another; this API sends it back as it came.
                turns.append(("user", [block.get("encrypted_content", "") for block in item["content"]]))
            elif kind.endswith("_output") or item.get("role") in ("developer", "system"):
                turns.append(("tool", []))
            elif turns and turns[-1][0] != "assistant":
                turns.append(("assistant", []))
        return turns

    def is_compaction(self):
        return self.items[-1].get("type") == "compaction_trigger"

    @staticmethod
    def cut_reply(_tokens):
        """A reply names its tokens only once it is complete."""
        return {"is_recorded": False}

    def events(self, number, step, sent):
        """The reply's events, then a list of those that complete it. A stalled one also lacks the
        event before that list, which ends its last block."""
        tokens = sent["tokens"]
        items = []
        if sent["kind"] == "compaction":
            items, step = [{"type": "compaction", "id": f"cmp_{number:04}", "encrypted_content": "c2VhbGVk"}], {}
        if "thinking" in step:
            items.append({"type": "reasoning", "id": f"rs_{number:04}", "summary": [{"type": "summary_text", "text": step["thinking"]}], "encrypted_content": "c2VhbGVk"})
        if "text" in step:
            items.append({"type": "message", "id": f"msg_{number:04}", "role": "assistant", "status": "completed", "content": [{"type": "output_text", "text": step["text"], "annotations": []}]})
        for at, (name, value) in enumerate(step.get("tools", [])):
            *namespace, name = name.split(".")
            call = {"id": f"fc_{number:04}{at:02}", "call_id": f"call_{number:04}{at:02}", "name": name, "status": "completed"} | ({"namespace": namespace[0]} if namespace else {})
            items.append(call | ({"type": "custom_tool_call", "input": value} if isinstance(value, str) else {"type": "function_call", "arguments": json.dumps(value)}))

        response = {"id": sent["request_id"], "object": "response", "model": self.model, "status": "in_progress", "output": []}
        input_tokens = tokens["input_uncached"] + tokens["cache_read"] + tokens["cache_write_5m"]
        usage = {
            "input_tokens": input_tokens,
            "input_tokens_details": {"cached_tokens": tokens["cache_read"], "cache_write_tokens": tokens["cache_write_5m"]},
            "output_tokens": tokens["output"],
            "output_tokens_details": {"reasoning_tokens": tokens["output_reasoning"]},
            "total_tokens": input_tokens + tokens["output"],
        }
        events = [{"type": "response.created", "response": response}]
        for at, item in enumerate(items):
            events.append({"type": "response.output_item.added", "output_index": at, "item": item | ({"content": []} if item["type"] == "message" else {})})
            if item["type"] == "message":
                events.append({"type": "response.output_text.delta", "output_index": at, "content_index": 0, "item_id": item["id"], "delta": step["text"]})
            events.append({"type": "response.output_item.done", "output_index": at, "item": item})
        return [*events, [{"type": "response.completed", "response": response | {"status": "completed", "output": items, "usage": usage}}]]
