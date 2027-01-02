import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { getRevealSecretsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { MarkdownText } from "./markdown-text";
import { CONTENT_REVISION } from "./session-fixtures";

const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

/** `text` formatted as a reply; returns the element that holds it. */
function renderReply(text: string): HTMLElement {
  return render(
    <QueryClientProvider client={new QueryClient()}>
      <MarkdownText
        text={text}
        source={{
          sessionId: "synthetic-session",
          source: "message",
          id: "synthetic-message",
          revision: CONTENT_REVISION,
        }}
        isWrappedAtFirst={false}
      />
    </QueryClientProvider>,
  ).container;
}

test("a reply's Markdown reads as formatted text", () => {
  const reply = renderReply(
    [
      "## What *changed*",
      "",
      "The **boundary** used `local time` &amp; kept 2 \\* 3 for &params;.",
      "It cuts at UTC now.",
      "",
      "> Quoted over",
      "> two lines",
      "",
      "3. Third",
      "4. Fourth",
      "   - nested",
      "",
      "- [x] tested",
      "- [ ] shipped",
      "",
      "| File | | Lines |",
      "| :-- | :-: | --: |",
      "| `a \\| b` | | 12 |",
      "",
      "- ```rust src/main.rs",
      "  fn main() {",
      "      run();",
      "  }",
      "  ```",
      "",
      "[calendar](https://docs.example/calendar), docs.example, www.docs.example and ops@docs.example",
    ].join("\n"),
  );
  expect(screen.getByRole("heading", { name: "What changed" })).toBeDefined();
  expect(screen.getByText("boundary").tagName).toBe("STRONG");
  expect(screen.getByText("local time").tagName).toBe("CODE");
  expect(reply.querySelector("p")?.textContent).toBe(
    "The boundary used local time & kept 2 * 3 for &params;.\nIt cuts at UTC now.",
  );
  expect(reply.querySelector("blockquote")?.textContent).toBe("Quoted over\n two lines");
  expect(reply.querySelector("ol")?.start).toBe(3);
  expect(screen.getByText("nested").closest("ol")).not.toBeNull();
  expect(screen.getByRole("checkbox", { name: "Done" })).toBeDefined();
  expect(screen.getByRole("checkbox", { name: "To do" })).toBeDefined();
  // The empty cell keeps its column, so the count stays under its own header.
  const table = within(screen.getByRole("region", { name: "Table" }));
  expect(table.getAllByRole("columnheader").map((cell) => cell.textContent)).toEqual([
    "File",
    "",
    "Lines",
  ]);
  expect(table.getAllByRole("cell").map((cell) => cell.textContent)).toEqual(["a | b", "", "12"]);
  expect(screen.getByRole("region", { name: "Code" }).textContent).toBe(
    "fn main() {\n    run();\n}",
  );
  expect(screen.getByText("rust src/main.rs")).toBeDefined();
  expect(
    screen.getAllByRole("link").map((link) => [link.textContent, link.getAttribute("href")]),
  ).toEqual([
    ["calendar", "https://docs.example/calendar"],
    ["www.docs.example", "https://www.docs.example/"],
    ["ops@docs.example", "mailto:ops@docs.example"],
  ]);
  for (const link of screen.getAllByRole("link")) {
    expect(link.getAttribute("target")).toBe("_blank");
    expect(link.getAttribute("rel")).toBe("noreferrer");
  }
});

test.each([
  ["a script", "<script>alert(1)</script>"],
  ["a script inside a paragraph", "hi <script src=https://evil.example/x.js></script> there"],
  ["an event handler", '<img src=x onerror="alert(1)">'],
  ["a frame in a list", "- <iframe srcdoc='<script>alert(1)</script>'></iframe>"],
  ["a style", "<style>body { display: none }</style>"],
  ["a closing tag", "</p></article></section><h1 id=turn-1>gone</h1>"],
  ["a script link", "[click](javascript:alert(1))"],
  ["a script link split by a reference", "[click](javascript&#58;alert(1))"],
  ["a script link split by a tab", "[click](<java\tscript:alert(1)>)"],
  ["a data link", "[click](data:text/html;base64,PHNjcmlwdD4=)"],
  ["a link over plain http to another computer", "[click](http://docs.example/a)"],
  ["a file link", "<file:///etc/passwd>"],
  ["a link into the page", "[click](#turn-1) [home](/settings)"],
  ["a reference link", "[click][x]\n\n[x]: javascript:alert(1)"],
  ["a definition of a file", "[1]: ./src/export.rs\n[^2]: README\n[config]: config/app.toml"],
])("%s in a reply stays text", (_, hostile) => {
  const reply = renderReply(hostile);
  expect(reply.querySelectorAll("a, script, style, img, iframe, h1, [id], [onerror]")).toHaveLength(
    0,
  );
  // What the reply says is all there, its reference as the character it stands for at most.
  const letters = (text: string) => text.replaceAll("&#58;", ":").replaceAll(/[^\w:;/.=#&]/g, "");
  expect(letters(reply.textContent)).toContain(letters(hostile.replace(/^- /, "")));
});

test("an image shows as its alt text and its address as a link, and is never loaded", () => {
  const reply = renderReply(
    "![usage chart](https://evil.example/beacon.png?id=1) [![build](https://evil.example/b.svg)](https://ci.example/)",
  );
  expect(reply.querySelector("img")).toBeNull();
  expect(reply.textContent).toBe(
    "usage chart (https://evil.example/beacon.png?id=1) build (https://evil.example/b.svg)",
  );
  // The badge's own address isn't a link inside the link around it.
  expect(screen.getAllByRole("link").map((link) => link.getAttribute("href"))).toEqual([
    "https://evil.example/beacon.png?id=1",
    "https://ci.example/",
  ]);
});

test("a labelled link names the host it opens, whatever its label or its address claims", () => {
  const reply = renderReply(
    "[the docs](https://docs.example/a) [github.com](https://github.com@other.example/a) [the app](http://localhost:3000) https://docs.example [mail us](mailto:ops@docs.example) <https://github.com@other.example/b>",
  );
  expect([...reply.querySelectorAll("a")].map((link) => [link.href, hostAfter(link)])).toEqual([
    ["https://docs.example/a", " (docs.example)"],
    ["https://other.example/a", " (other.example)"],
    ["http://localhost:3000/", " (localhost:3000)"],
    // Its address is its label.
    ["https://docs.example/", undefined],
    ["mailto:ops@docs.example", " (ops@docs.example)"],
    // Its address is its label, which reads as another host's.
    ["https://other.example/b", " (other.example)"],
  ]);
});

/** The host shown after `link`, which the style sheet draws from this attribute. */
function hostAfter(link: Element): string | undefined {
  const next = link.nextElementSibling;
  return next instanceof HTMLElement ? next.dataset["host"] : undefined;
}

test("a link whose label or title would hide its address shows it", () => {
  const reply = renderReply(
    '[](https://evil.example/a) [https://bank.example](https://evil.example/b "https://bank.example")',
  );
  expect(reply.textContent).toBe(
    ' (https://evil.example/a) https://bank.example (https://evil.example/b "https://bank.example")',
  );
  expect(screen.getAllByRole("link").map((link) => link.textContent)).toEqual([
    "https://evil.example/a",
    "https://evil.example/b",
  ]);
});

// Each took the parser 8 seconds or more before its limits, past the test's timeout.
test.each([
  ["lists in lists", `${"- ".repeat(100_000)}bottom`],
  ["numbered lists in lists", `${"1. ".repeat(100_000)}bottom`],
  ["a definition whose label never ends", `[x${"\nb".repeat(100_000)}\nbottom`],
  ["a definition whose title never ends", `[x]: a '${"\nb".repeat(100_000)}\nbottom`],
])("200 KB of %s draws at once", (_, text) => {
  const reply = renderReply(text);
  expect(reply.textContent).toContain("bottom");
  expect(reply.querySelectorAll("li").length).toBeLessThan(20);
});

test("a fence that never closes, deep nesting and a wide table draw to their end", () => {
  renderReply("```\nstill <b>streaming</b>\n");
  expect(screen.getByRole("region", { name: "Code" }).textContent).toBe("still <b>streaming</b>");
  cleanup();

  const deep = renderReply(`${"> ".repeat(500)}bottom\n\n${"*a ".repeat(500)}${"b* ".repeat(500)}`);
  expect(deep.querySelectorAll("blockquote").length).toBeLessThan(20);
  expect(deep.querySelectorAll("em").length).toBeLessThan(20);
  expect(deep.textContent).toContain("bottom");
  cleanup();

  const row = (cell: string) => `|${`${cell}|`.repeat(200)}`;
  renderReply([row("head"), row("---"), row("cell")].join("\n"));
  const table = within(screen.getByRole("region", { name: "Table" }));
  expect(table.getAllByRole("cell")).toHaveLength(200);
});

test("a paragraph too long to have been written stays as written", () => {
  const reply = renderReply(`${"**a** ".repeat(1000)}\n\n**b**`);
  expect([...reply.querySelectorAll("strong")].map((strong) => strong.textContent)).toEqual(["b"]);
  expect(reply.textContent).toContain("**a** **a**");
});

test("a reply of more syntax than the page can draw at once shows as written", () => {
  const fences = "```\na\n```\n".repeat(3000);
  const reply = renderReply(fences);
  expect(screen.queryByRole("region", { name: "Code" })).toBeNull();
  expect(reply.textContent).toBe(fences);
});

test.each([
  ["a paragraph", "key [secret:test-rule:0]: rotate it", "Reveal the test-rule secret"],
  ["emphasis", "**[secret:test-rule:0]**", "Reveal the test-rule secret"],
  ["inline code", "`KEY=[secret:test-rule:0]`", "Reveal the test-rule secret"],
  ["a link's label", "[a [secret:test-rule:0]](https://a.example)", "Reveal the test-rule secret"],
  ["a placeholder before `(`", "[secret:test-rule:0](see below)", "Reveal the test-rule secret"],
  [
    "a link's address",
    "[docs](https://a.example/?key=[secret:test-rule:0])",
    "Reveal the test-rule secret",
  ],
  ["a bare address", "https://a.example/?key=[secret:test-rule:0]", "Reveal the test-rule secret"],
  [
    "a line like a link's definition",
    "[secret:test-rule:0]: the key",
    "Reveal the test-rule secret",
  ],
  ["a table cell", "| Key |\n| --- |\n| [secret:test-rule:0] |", "Reveal the test-rule secret"],
  ["raw HTML", '<a href="[secret:test-rule:0]">', "Reveal the test-rule secret"],
  ["a code block", "```\nKEY=[secret:test-rule:0]\n```", "Reveal 1 secret"],
  [
    "a code block's opening line",
    "```sh KEY=[secret:test-rule:0]\nrun\n```",
    "Reveal the test-rule secret",
  ],
])("a masked secret in %s reveals", async (_, text, name) => {
  server.use(getRevealSecretsMockHandler({ secrets: ["synthetic-value"] }));
  const reply = renderReply(text);
  const reveal = screen.getByRole("button", { name });
  // A press on the reveal never opens an address, and none leaves with the secret masked in it.
  expect(reveal.closest("a")).toBeNull();
  for (const link of reply.querySelectorAll("a")) expect(link.href).not.toContain("secret");
  fireEvent.click(reveal);
  expect(await screen.findByText(/synthetic-value/)).toBeDefined();
});
