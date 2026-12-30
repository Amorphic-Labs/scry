// @vitest-environment node
import { readFileSync } from "node:fs";
import { MessageContent } from "@scry/api/model";
import type { Message } from "@scry/api/model";
import { expect, test } from "vite-plus/test";
import { z } from "zod";
import { conversation, messageSource, resultSource, turnPrompt } from "./conversation-entries";
import { blocks, message, text } from "./session-fixtures";

/** A model message asking for `name`, with call id `id`. */
function call(id: string, name: string): Message {
  return message(
    `use-${id}`,
    "assistant",
    blocks({ type: "tool_use", tool_call_id: id, name, input: "{}" }),
    { turnId: "t1" },
  );
}

/** A person's line carrying call `id`'s result. */
function result(id: string): Message {
  return message(
    `result-${id}`,
    "user",
    blocks({
      type: "tool_result",
      tool_call_id: id,
      content: { kind: "inline", text: "ok" },
      is_error: false,
    }),
    { turnId: "t1" },
  );
}

test("a run of calls is one entry, its results joined to it, and the next reply reads them", () => {
  const thread = conversation([
    message("p", "user", blocks(text("Fix the test")), { turnId: "t1" }),
    call("a", "Read"),
    result("a"),
    call("b", "Edit"),
    result("b"),
    message("r", "assistant", blocks(text("Done")), { turnId: "t1" }),
  ]);
  const entries = thread.turns[0]?.entries ?? [];
  expect(entries.map((entry) => entry.kind)).toEqual(["message", "calls", "message"]);
  const run = entries[1];
  expect(run?.kind === "calls" ? run.calls.map((block) => block.name) : []).toEqual([
    "Read",
    "Edit",
  ]);
  expect([...thread.results.keys()]).toEqual(["a", "b"]);
  const reply = entries[2];
  expect(reply?.kind === "message" ? reply.readCalls.map((block) => block.name) : []).toEqual([
    "Read",
    "Edit",
  ]);
});

test("only a message marked injected becomes a grey line; an unmarked one stays a prompt", () => {
  const reminder = {
    ...message("m", "user", blocks(text("<system-reminder>"))),
    is_injected: true,
  };
  const unmarked = message("u", "user", blocks(text("Hello")));
  const entries = conversation([reminder, unmarked]).turns[0]?.entries ?? [];
  expect(entries.map((entry) => entry.kind)).toEqual(["injected", "message"]);
});

test("consecutive injected lines are one run, and a message between them starts another", () => {
  const injected = (id: string) => ({
    ...message(id, "user", blocks(text(`<system-reminder> ${id}`))),
    is_injected: true,
  });
  const entries =
    conversation([
      injected("a"),
      injected("b"),
      injected("c"),
      message("p", "user", blocks(text("Hello"))),
      injected("d"),
    ]).turns[0]?.entries ?? [];
  expect(
    entries.map((entry) =>
      entry.kind === "injected" ? entry.messages.map((line) => line.id) : entry.kind,
    ),
  ).toEqual([["a", "b", "c"], "message", ["d"]]);
});

test("a tool result the harness marks injected joins its call and draws no harness line", () => {
  const thread = conversation([
    call("a", "Read"),
    { ...result("a"), is_injected: true },
    {
      ...message("m", "user", blocks(text("<system-reminder>")), { turnId: "t1" }),
      is_injected: true,
    },
    message("r", "assistant", blocks(text("Done")), { turnId: "t1" }),
  ]);
  const entries = thread.turns[0]?.entries ?? [];
  expect(entries.map((entry) => entry.kind)).toEqual(["calls", "injected", "message"]);
  const reply = entries[2];
  expect(reply?.kind === "message" ? reply.readCalls.map((block) => block.name) : []).toEqual([
    "Read",
  ]);
});

test("side-chain messages leave the thread and are counted", () => {
  const thread = conversation([
    message("p", "user", blocks(text("Main prompt")), { turnId: "t1" }),
    message("s", "user", blocks(text("Side prompt")), { turnId: "t1", isSidechain: true }),
  ]);
  expect(thread.sidechainCount).toBe(1);
  expect(thread.turns.map(turnPrompt)).toEqual(["Main prompt"]);
});

test.each([
  { name: "a main thread with a side chain", sidechains: [false, true], shown: ["m0"], left: 1 },
  {
    name: "a subagent's own session, all side chain",
    sidechains: [true, true],
    shown: ["m0", "m1"],
    left: 0,
  },
  { name: "a main thread alone", sidechains: [false, false], shown: ["m0", "m1"], left: 0 },
  { name: "no messages", sidechains: [], shown: [], left: 0 },
])(
  "side chains leave the thread only where it has a main one: $name",
  ({ sidechains, shown, left }) => {
    const thread = conversation(
      sidechains.map((isSidechain, index) =>
        message(`m${String(index)}`, "user", blocks(text(`Prompt ${String(index)}`)), {
          isSidechain,
        }),
      ),
    );
    expect(thread.turns.flatMap((turn) => turn.entries.map((entry) => entry.key))).toEqual(shown);
    expect(thread.sidechainCount).toBe(left);
  },
);

test("a reply in the next turn doesn't claim an interrupted turn's results", () => {
  const thread = conversation([
    message("p1", "user", blocks(text("Run it")), { turnId: "t1" }),
    call("a", "Bash"),
    result("a"),
    message("p2", "user", blocks(text("Stop, do this instead")), { turnId: "t2" }),
    message("r2", "assistant", blocks(text("OK")), { turnId: "t2" }),
  ]);
  const reply = thread.turns[1]?.entries.at(-1);
  expect(reply?.kind === "message" ? reply.readCalls : undefined).toEqual([]);
});

test("a result with no stored call, or whose call isn't in the transcript, stands alone", () => {
  const thread = conversation([
    message(
      "use",
      "assistant",
      blocks({ type: "tool_use", tool_call_id: null, name: "Bash", input: "{}" }),
      { turnId: "t1" },
    ),
    message(
      "res",
      "user",
      blocks({
        type: "tool_result",
        tool_call_id: null,
        content: { kind: "inline", text: "ok" },
        is_error: false,
      }),
      { turnId: "t1" },
    ),
    result("missing"),
  ]);
  expect(thread.turns[0]?.entries.map((entry) => [entry.kind, entry.key])).toEqual([
    ["calls", "use-0"],
    ["result", "res-0"],
    ["result", "result-missing-0"],
  ]);
  expect([...thread.results.keys()]).toEqual(["missing"]);
});

/** The contents the server's `message_content_serializes_to_the_wire_form_the_web_parses` sends. */
const SENT = z
  .array(MessageContent)
  .parse(
    JSON.parse(
      readFileSync(
        new URL(
          "../../../../../../../../crates/server/tests/fixtures/message-content.json",
          import.meta.url,
        ),
        "utf8",
      ),
    ),
  );

test("each content variant the server sends parses, and a shown result reveals from its row", () => {
  const thread = conversation(
    SENT.map((content, index) => message(`m${String(index)}`, "user", content, { turnId: "t1" })),
  );
  const entries = thread.turns.flatMap((turn) => turn.entries);
  // The unstored result shows as a result too; the message no content row holds adds no entry,
  // and the withheld one shows as withheld.
  expect(entries.map((entry) => [entry.kind, entry.key])).toEqual([
    ["result", "m0-0"],
    ["result", "m0-1"],
    ["result", "m0-2"],
    ["withheld", "m2"],
  ]);
  const sources = entries.flatMap((entry) =>
    entry.kind === "result" && entry.result.content.kind !== "unstored"
      ? [resultSource(entry.result.content, messageSource("s", entry.message))]
      : [],
  );
  // The message's revision and its stored result's differ, so each source must take its own.
  expect(sources).toEqual([
    {
      sessionId: "s",
      source: "message",
      id: "m0",
      revision: { normalizer_version: 2, content_hash: "18446744073709551615" },
    },
    {
      sessionId: "s",
      source: "tool_result",
      id: "07070707070707070707070707070707",
      revision: { normalizer_version: 3, content_hash: "9007199254740993" },
    },
  ]);
});
