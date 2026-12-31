import { act, cleanup, fireEvent, screen, waitFor, within } from "@testing-library/react";
import { Profiler, createRef } from "react";
import { afterEach, expect, test, vi } from "vite-plus/test";
import { TURN, step } from "./session-fixtures";
import { renderInRouter } from "#/test-router";
import { TurnRail } from "./turn-rail";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

test("the rail follows its transcript pane at the reference reading line without rendering on scroll", async () => {
  const renders = vi.fn();
  const conversationRef = createRef<HTMLDivElement>();
  const scrollRef = createRef<HTMLElement>();
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    const scrollTop = scrollRef.current?.scrollTop ?? 0;
    if (this.id === "conversation") return new DOMRect(0, -scrollTop, 500, 1000);
    if (this.id === "first-turn") return new DOMRect(0, -scrollTop, 500, 500);
    if (this.id === "second-turn") return new DOMRect(0, 500 - scrollTop, 500, 500);
    return new DOMRect();
  });
  await renderInRouter(
    <>
      <section ref={scrollRef} aria-label="Transcript">
        <div id="conversation" ref={conversationRef}>
          <section id="first-turn" />
          <section id="second-turn" />
        </div>
      </section>
      <Profiler id="rail" onRender={renders}>
        <TurnRail
          conversationRef={conversationRef}
          scrollRef={scrollRef}
          turns={[
            {
              elementId: "first-turn",
              number: 1,
              prompt: "First prompt",
              reply: null,
              facts: null,
            },
            {
              elementId: "second-turn",
              number: 2,
              prompt: "Second prompt",
              reply: null,
              facts: null,
            },
          ]}
        />
      </Profiler>
    </>,
    "/",
  );
  const rail = screen.getByRole("navigation", { name: "Turns" });
  const first = within(rail).getByRole("button", { name: "Turn 1: First prompt" });
  const second = within(rail).getByRole("button", { name: "Turn 2: Second prompt" });
  expect(first.getAttribute("aria-current")).toBe("location");
  expect(second.hasAttribute("aria-current")).toBe(false);
  const pane = screen.getByRole("region", { name: "Transcript" });
  const band = rail.querySelector<HTMLElement>('[style*="--height"]');
  expect(band?.style.getPropertyValue("--height")).toBe("40%");
  const rendersBeforeScroll = renders.mock.calls.length;
  pane.scrollTop = 400;
  const viewport = document.defaultView;
  if (viewport === null) throw new Error("The rail needs a browser viewport");
  fireEvent.scroll(viewport);
  expect(first.getAttribute("aria-current")).toBe("location");
  fireEvent.scroll(pane);
  // At 40% of a 400px pane, the reading line is at 560px, inside the second turn.
  expect(second.getAttribute("aria-current")).toBe("location");
  expect(first.hasAttribute("aria-current")).toBe(false);
  expect(band?.style.getPropertyValue("--top")).toBe("40%");
  expect(band?.style.getPropertyValue("--height")).toBe("40%");
  expect(renders.mock.calls).toHaveLength(rendersBeforeScroll);
  const scroll = vi.spyOn(Element.prototype, "scrollIntoView");
  fireEvent.click(second);
  expect(scroll).toHaveBeenCalledWith({ block: "start" });
  expect(scroll.mock.contexts.at(-1)).toBe(document.getElementById("second-turn"));
});

test("a scroll that changes the transcript's height moves the band with it and the ticks once it settles", async () => {
  const resized = new Set<() => void>();
  vi.stubGlobal(
    "ResizeObserver",
    class {
      constructor(callback: () => void) {
        resized.add(callback);
      }
      observe() {}
      disconnect() {}
    },
  );
  let height = 1000;
  vi.spyOn(HTMLElement.prototype, "clientHeight", "get").mockReturnValue(400);
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
    this: HTMLElement,
  ) {
    return new DOMRect(0, this.id === "turn-2" ? height - 500 : 0, 500, height);
  });
  const renders = vi.fn();
  const conversationRef = createRef<HTMLDivElement>();
  const scrollRef = createRef<HTMLElement>();
  await renderInRouter(
    <>
      <section ref={scrollRef} aria-label="Transcript">
        <div ref={conversationRef}>
          <section id="turn-1" />
          <section id="turn-2" />
        </div>
      </section>
      <Profiler id="rail" onRender={renders}>
        <TurnRail
          conversationRef={conversationRef}
          scrollRef={scrollRef}
          turns={[1, 2].map((number) => ({
            elementId: `turn-${String(number)}`,
            number,
            prompt: null,
            reply: null,
            facts: null,
          }))}
        />
      </Profiler>
    </>,
    "/",
  );
  const rail = screen.getByRole("navigation", { name: "Turns" });
  const second = within(rail).getByRole("button", { name: "Turn 2" });
  const band = rail.querySelector<HTMLElement>('[style*="--height"]');
  const resizeTo = (next: number) => {
    height = next;
    for (const callback of resized) callback();
  };
  vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"] });
  renders.mockClear();

  resizeTo(1600);
  resizeTo(2000);
  fireEvent.scroll(screen.getByRole("region", { name: "Transcript" }));
  expect(band?.style.getPropertyValue("--height")).toBe("20%");
  expect(second.style.getPropertyValue("--at")).toBe("50%");
  expect(renders).not.toHaveBeenCalled();
  act(() => {
    vi.runAllTimers();
  });
  expect(second.style.getPropertyValue("--at")).toBe("75%");
  expect(renders).toHaveBeenCalledOnce();

  // A narrow window hides the rail, so nothing there needs placing.
  rail.style.display = "none";
  resizeTo(4000);
  act(() => {
    vi.runAllTimers();
  });
  expect(renders).toHaveBeenCalledOnce();
});

test.each([
  {
    name: "a turn with spend reads its split by billing kind",
    cost: { included: 2_870_000_000, overflow: 0, metered: 3_830_000_000, unknown: 0 },
    reads:
      "Turn 1Fix the buildCost≈$6.70By billing kindAPI $3.83 · Plan value ≈$2.87Duration1 m 00 s",
  },
  {
    name: "a turn with no spend has no split",
    cost: { included: 0, overflow: 0, metered: 0, unknown: 0 },
    reads: "Turn 1Fix the buildCost≈$0.00Duration1 m 00 s",
  },
])("$name in its tick's hover card", async ({ cost, reads }) => {
  const startMs = Date.UTC(2026, 10, 1, 1);
  await renderInRouter(
    <TurnRail
      conversationRef={createRef()}
      scrollRef={createRef()}
      turns={[
        {
          elementId: "turn",
          number: 1,
          prompt: "Fix the build",
          reply: null,
          facts: {
            step: step("turn", TURN),
            number: 1,
            laneSteps: [],
            calls: { count: 1, cost, unpricedLineCount: 0 },
            errorCount: 0,
            deniedCount: 0,
            startMs,
            durationMs: 60_000,
            endMs: startMs + 60_000,
            context: null,
          },
        },
      ]}
    />,
    "/",
  );
  const tick = screen.getByRole("button", { name: "Turn 1: Fix the build" });
  fireEvent.pointerEnter(tick);
  fireEvent.mouseEnter(tick);
  fireEvent.mouseMove(tick);
  const tip = await waitFor(() => {
    const content = document.querySelector("[data-slot=tooltip-content]");
    if (content === null) throw new Error("no tooltip is open");
    return content;
  });
  expect(tip.textContent).toBe(reads);
});
