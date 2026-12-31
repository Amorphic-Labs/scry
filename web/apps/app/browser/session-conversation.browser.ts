import { expect, test } from "@playwright/test";
import type { Message } from "@scry/api/model";
import { load } from "./pages";
import { PATHS_VARIABLE, parseParameterPaths } from "./route-paths";

// A formatted reply collapses repeated spaces in its text, as Markdown does, but never in a secret
// or in inline code, which a reader copies to use.

const SECRET = "-----BEGIN KEY-----\nab  cd\n-----END KEY-----";

const REPLY: Message = {
  id: "reply",
  turn_id: "turn",
  parent_id: null,
  ts: "2026-11-01T01:00:00Z",
  role: "assistant",
  is_sidechain: false,
  is_injected: null,
  is_api_error: false,
  llm_call_id: null,
  content: {
    kind: "blocks",
    blocks: [{ type: "text", text: "# Key [secret:test-rule:0]\n\nRun `awk -F'   '`." }],
    revision: { normalizer_version: 3, content_hash: "1" },
  },
  position: "00000001",
};

test("a reply's revealed secret and inline code read exactly as they are stored", async ({
  page,
}) => {
  const path = parseParameterPaths(process.env[PATHS_VARIABLE])["typical"]?.[
    "/sessions/$sessionId/"
  ];
  if (path === undefined) throw new Error("no link the warm-up followed reaches a session");
  await page.route("**/api/v0/sessions/*/messages*", (route) => {
    // A running session reads on from its last message.
    const isFirstPage = !new URL(route.request().url()).searchParams.has("page_token");
    return route.fulfill({ json: { items: isFirstPage ? [REPLY] : [], next_page_token: null } });
  });
  await page.route("**/api/v0/sessions/*/secrets/**", (route) =>
    route.fulfill({ json: { secrets: [SECRET] } }),
  );
  await load(page, path, "typical");
  const transcript = page.getByRole("region", { name: "Conversation transcript" });
  await transcript.getByRole("button", { name: "Reveal the test-rule secret" }).click();
  const code = transcript.locator("code");
  await expect(code).toHaveCount(2);
  expect(
    await code.evaluateAll((elements: HTMLElement[]) =>
      elements.map((element) => element.innerText),
    ),
  ).toEqual([SECRET, "awk -F'   '"]);
});
