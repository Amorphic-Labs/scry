import { getTimelineMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { QueryClient, QueryClientProvider, useInfiniteQuery } from "@tanstack/react-query";
import { cleanup, fireEvent, screen, within } from "@testing-library/react";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { NO_VALUE, formatCompactDuration } from "#/components/charts/format";
import { BASH, LLM_CALL, TURN, step } from "./session-fixtures";
import { timelineOptions } from "./session-queries";
import { SessionStatistics } from "./session-statistics";
import { turnFacts } from "./session-steps";
import type { StepContext } from "./session-steps";
import { renderInRouter } from "#/test-router";

const SESSION_ID = "00000000000000000000000000000001";
const STEPS = [
  step("turn", TURN, { durationSeconds: 60 }),
  step("model", LLM_CALL, { turnId: "turn", durationSeconds: 5 }),
  step("first-tool", BASH, { turnId: "turn", startSecond: 5, durationSeconds: 20 }),
  step("second-tool", BASH, {
    turnId: "turn",
    startSecond: 30,
    durationSeconds: 10,
    status: "error",
  }),
];
const CONTEXT: StepContext = {
  turnNumbers: new Map([["turn", 1]]),
  prompts: new Map([["turn", "Inspect the recorded command"]]),
  toolArguments: new Map(),
};
const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

function Statistics({ onOpenStep }: { onOpenStep: (id: string) => void }) {
  const timeline = useInfiniteQuery(timelineOptions(SESSION_ID));
  return (
    <SessionStatistics
      timeline={timeline}
      turns={turnFacts(STEPS, null, undefined)}
      runningUntilMs={null}
      model="claude-opus-4"
      contextWindowTokens={200_000}
      context={CONTEXT}
      isChild={false}
      onOpenStep={onOpenStep}
    />
  );
}

async function renderStatistics(onOpenStep = vi.fn(), steps = STEPS) {
  server.use(getTimelineMockHandler({ items: steps, next_page_token: null }));
  await renderInRouter(
    <QueryClientProvider
      client={new QueryClient({ defaultOptions: { queries: { retry: false } } })}
    >
      <Statistics onOpenStep={onOpenStep} />
    </QueryClientProvider>,
    "/",
  );
  return onOpenStep;
}

test("statistics totals include every group while exact turn and group actions open recorded steps", async () => {
  const open = await renderStatistics();
  const table = await screen.findByRole("table", { name: "Steps" });
  const footer = table.querySelector("tfoot");
  if (footer === null) throw new Error("Statistics must show its group totals");
  const cells = within(footer).getAllByRole("cell");
  expect(cells.slice(0, 5).map((cell) => cell.textContent)).toEqual([
    "2 groups",
    "3",
    "1",
    "0",
    formatCompactDuration(35_000),
  ]);
  fireEvent.click(
    within(table).getByRole("button", { name: "Show the first Bash step in the timeline" }),
  );
  expect(open).toHaveBeenLastCalledWith("first-tool");
  fireEvent.click(
    screen.getByRole("button", {
      name: "Show turn 1 in the timeline: Inspect the recorded command",
    }),
  );
  expect(open).toHaveBeenLastCalledWith("turn");
  expect(screen.getByText("0", { selector: "span[aria-hidden=true]" })).toBeDefined();
});

test("the totals count a step inside another step once", async () => {
  // A model call inside the first Bash call: its 4 s are in that call's total too.
  await renderStatistics(vi.fn(), [
    ...STEPS,
    step("nested", LLM_CALL, {
      turnId: "turn",
      parentId: "first-tool",
      startSecond: 6,
      durationSeconds: 4,
    }),
  ]);
  const table = await screen.findByRole("table", { name: "Steps" });
  const footer = table.querySelector("tfoot");
  if (footer === null) throw new Error("statistics shows no group totals");
  const cells = within(footer).getAllByRole("cell");
  expect(cells[1]?.textContent).toBe("4");
  // 5 s and 4 s of model calls, 20 s and 10 s of Bash with the nested 4 s once: 35 s, not 39 s.
  expect(cells[4]?.textContent).toBe(formatCompactDuration(35_000));
});

test("step averages count recorded zeros and leave out steps with no end", async () => {
  await renderStatistics(vi.fn(), [
    step("timed", BASH, { durationSeconds: 10 }),
    step("instant", BASH, { durationSeconds: 0 }),
    step("untimed", BASH, { durationSeconds: null }),
    step("model", LLM_CALL, { durationSeconds: null }),
  ]);
  const table = within(await screen.findByRole("table", { name: "Steps" }));
  const cellsOf = (name: RegExp) =>
    within(table.getByRole("row", { name }))
      .getAllByRole("cell")
      .map((cell) => cell.textContent);
  const bash = cellsOf(/Bash/u);
  expect(bash[1]).toBe("3");
  expect(bash[4]).toBe(formatCompactDuration(10_000));
  expect(bash[7]).toBe(formatCompactDuration(5000));
  const model = cellsOf(/Opus 4/u);
  expect(model[4]).toBe(NO_VALUE);
  expect(model[7]).toBe(NO_VALUE);
});
