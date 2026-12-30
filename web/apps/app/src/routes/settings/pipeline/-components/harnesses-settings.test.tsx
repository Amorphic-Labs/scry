import { getHarnessesQueryKey } from "@scry/api/endpoints/pipeline-health/pipeline-health";
import { getHarnessesMockHandler } from "@scry/api/endpoints/pipeline-health/pipeline-health.msw";
import { getLagUrl } from "@scry/api/endpoints/pipeline/pipeline";
import { getLagMockHandler } from "@scry/api/endpoints/pipeline/pipeline.msw";
import type { HarnessStatus } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { HarnessesSettings } from "./harnesses-settings";

const server = setupServer();

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => {
  server.close();
});

const MINUTE_MS = 60_000;

/** Claude Code, installed with every setting on, whose transcripts are its newest stream. */
const CLAUDE_CODE: HarnessStatus = {
  harness: "claude-code",
  install: {
    kind: "found",
    binary: "/usr/bin/claude",
    version: { text: "2.1.318", is_untested: false },
  },
  settings: [{ key: "CLAUDE_CODE_ENABLE_TELEMETRY", is_on: true }],
  plan: [],
  streams: [
    { stream: "claude-code.otel", role: "otel" },
    { stream: "claude-code.transcript", role: "session_log" },
  ],
};

/** Codex, at a version scry wasn't tested with, with its OTel export off. */
const CODEX: HarnessStatus = {
  harness: "codex",
  install: {
    kind: "found",
    binary: "/usr/bin/codex",
    version: { text: "0.166.0", is_untested: true },
  },
  settings: [
    { key: "history.persistence", is_on: true },
    { key: "otel.exporter", is_on: false },
  ],
  plan: [{ file: "codex-home/config.toml", text: '[otel]\nexporter = "otlp-http"' }],
  streams: [{ stream: "codex.rollout", role: "session_log" }],
};

/** A harness scry knows that isn't on this host. */
const ABSENT: HarnessStatus = {
  harness: "synthetic-harness",
  install: { kind: "absent" },
  settings: [{ key: "telemetry", is_on: false }],
  plan: [],
  streams: [],
};

/** A harness on this host whose version its binary didn't report. */
const UNREAD: HarnessStatus = {
  harness: "synthetic-unread",
  install: { kind: "found", binary: "/usr/bin/synthetic-unread", version: null },
  settings: [{ key: "telemetry", is_on: true }],
  plan: [],
  streams: [{ stream: "synthetic-unread.events", role: "otel" }],
};

/**
 * Answers the harnesses with all four, and the lag with Claude Code's streams' newest rows and
 * `freshnessErrors`.
 */
function serveHarnesses(freshnessErrors: ReadonlyArray<{ table: string; error: string }> = []) {
  const ago = (minutes: number) => new Date(Date.now() - minutes * MINUTE_MS).toISOString();
  server.use(
    getHarnessesMockHandler({ harnesses: [CLAUDE_CODE, CODEX, ABSENT, UNREAD] }),
    getLagMockHandler({
      lag_rows: 0,
      normalizer_inputs: [],
      settle_loops: [],
      cursors: [],
      freshness: [
        { stream: "claude-code.otel", newest: ago(5), role: "otel" },
        { stream: "claude-code.transcript", newest: ago(1), role: "session_log" },
      ],
      freshness_errors: [...freshnessErrors],
      replays: [],
      counting_start: null,
    }),
  );
}

/** Renders the section, and returns its query client. */
function renderSettings(): QueryClient {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <HarnessesSettings />
    </QueryClientProvider>,
  );
  return client;
}

/** The cells of the row whose first cell reads `name`. */
function rowCells(name: string): HTMLElement[] {
  const row = screen
    .getAllByRole("row")
    .find((candidate) => within(candidate).queryAllByRole("cell")[0]?.textContent === name);
  if (row === undefined) throw new Error(`cannot find the row of ${name}`);
  return within(row).getAllByRole("cell");
}

/** Each cell's text in the row whose first cell reads `name`. */
function rowText(name: string): Array<string | null> {
  return rowCells(name).map((cell) => cell.textContent);
}

test("shows an installed harness set up, with its sources, version and newest record", async () => {
  serveHarnesses();
  renderSettings();
  await screen.findByText("1 min ago");

  // Harness, sources, version, last received, status.
  expect(rowText("Claude Code")).toEqual([
    "Claude Code",
    "OTel, Transcripts",
    "2.1.318",
    "1 min ago",
    "Set up",
  ]);
  // On a phone the row keeps its harness, version and status.
  const [, sources, , lastReceived] = rowCells("Claude Code");
  expect(sources?.className).toContain("max-sm:hidden");
  expect(lastReceived?.className).toContain("max-sm:hidden");
});

test("marks a version scry wasn't tested with as untested", async () => {
  serveHarnesses();
  renderSettings();
  await screen.findByText("1 min ago");

  expect(rowText("Codex")[2]).toBe(
    "0.166.0Untested: Newer than the newest version of its range scry was tested with, or its range has none",
  );
  expect(rowText("Claude Code")[2]).not.toContain("Untested");
});

test("marks an installed harness whose version couldn't be read as untested", async () => {
  serveHarnesses();
  renderSettings();
  await screen.findByText("1 min ago");

  expect(rowText("synthetic-unread").slice(2)).toEqual([
    "unknownUntested: Its version couldn't be read, so scry can't tell whether it was tested",
    "never",
    "Set up",
  ]);
});

test("calls a harness with no setting it can check installed, not set up", async () => {
  serveHarnesses();
  server.use(getHarnessesMockHandler({ harnesses: [{ ...UNREAD, settings: [] }] }));
  renderSettings();
  await screen.findByRole("cell", { name: "synthetic-unread" });

  expect(rowText("synthetic-unread").at(-1)).toBe("Installed");
});

test("says when the newest records couldn't be read, with a retry, and shows no times", async () => {
  server.use(
    getHarnessesMockHandler({ harnesses: [CLAUDE_CODE, ABSENT] }),
    http.get(`*${getLagUrl()}`, () =>
      HttpResponse.json(
        { type: "/problems/internal", title: "Internal", status: 500, detail: "Postgres is down" },
        { status: 500, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  renderSettings();

  // The failed read is a warning icon after the Last received label, whose card carries the retry.
  const warning = await screen.findByRole("button", {
    name: /^Couldn't read the newest records: .* Last received shows a dash\.$/u,
  });
  fireEvent.click(warning);
  expect(await screen.findByRole("button", { name: "Retry" })).toBeTruthy();
  expect(rowText("Claude Code")[3]).toBe("–");
  expect(rowText("synthetic-harness")[3]).toBe("–");
});

test("names the raw tables the lag couldn't read, and shows no 'never' while one failed", async () => {
  serveHarnesses([{ table: "raw_otel_logs", error: "ClickHouse timed out" }]);
  renderSettings();
  await screen.findByText("1 min ago");

  expect(
    screen.getByRole("button", {
      name: /^Couldn't read raw_otel_logs, so last received times may be older/u,
    }),
  ).toBeTruthy();
  expect(rowText("Claude Code")[3]).toBe("1 min ago");
  expect(rowText("Codex")[3]).toBe("–");
});

test("says a harness without a binary isn't installed and never sent a record", async () => {
  serveHarnesses();
  renderSettings();
  await screen.findByText("1 min ago");

  expect(rowText("synthetic-harness")).toEqual([
    "synthetic-harness",
    "",
    "–",
    "never",
    "Not installed",
  ]);
});

test("folds out the settings a harness has off and the edits that turn them on", async () => {
  serveHarnesses();
  renderSettings();
  await screen.findByText("1 min ago");

  expect(rowText("Codex")[3]).toBe("never");
  const needsSetup = screen.getByRole("button", { name: "Needs setup" });
  expect(needsSetup.getAttribute("aria-expanded")).toBe("false");
  expect(screen.queryByText("otel.exporter")).toBeNull();

  fireEvent.click(needsSetup);
  expect(needsSetup.getAttribute("aria-expanded")).toBe("true");
  // Only the setting that is off, then the file and the exact text to add to it.
  expect(screen.getByText("otel.exporter")).toBeTruthy();
  expect(screen.queryByText(/history\.persistence/u)).toBeNull();
  expect(screen.getByText("codex-home/config.toml")).toBeTruthy();
  const code = screen.getByRole("region", { name: "Code" });
  expect(code.textContent).toBe('[otel]\nexporter = "otlp-http"');
  // A long line scrolls in its block rather than widen the table past a phone.
  expect(code.closest(".w-0.min-w-full")).not.toBeNull();
  // A set-up harness and one not installed offer nothing to fold out, and nothing edits a file: the
  // only other buttons are the code block's, which wraps and copies its text.
  expect(
    screen
      .getAllByRole("button")
      .filter((button) => button.querySelector("[data-tip-icon]") === null)
      .map((button) => button.getAttribute("aria-label") ?? button.textContent),
  ).toEqual(["Needs setup", "Wrap lines", "Copy"]);
});

test("closes a harness's setup plan once a refetch finds every setting on", async () => {
  serveHarnesses();
  const client = renderSettings();
  await screen.findByText("1 min ago");
  fireEvent.click(screen.getByRole("button", { name: "Needs setup" }));
  expect(screen.getByText(/^Off:/u)).toBeTruthy();

  const setUpCodex: HarnessStatus = {
    ...CODEX,
    settings: CODEX.settings.map((setting) => ({ ...setting, is_on: true })),
    plan: [],
  };
  server.use(getHarnessesMockHandler({ harnesses: [CLAUDE_CODE, setUpCodex, ABSENT, UNREAD] }));
  await client.refetchQueries({ queryKey: getHarnessesQueryKey() });

  await waitFor(() => {
    expect(rowText("Codex")[4]).toBe("Set up");
  });
  expect(screen.queryByText(/^Off:/u)).toBeNull();
});
