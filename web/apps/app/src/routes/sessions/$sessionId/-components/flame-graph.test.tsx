import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import type { ReactNode } from "react";
import { afterEach, expect, test } from "vite-plus/test";
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from "#/components/ui/dropdown-menu";
import { Dialog, DialogContent, DialogTitle } from "#/components/ui/dialog";
import { InfoTip } from "#/components/ui/info-tip";
import { Tooltip, TooltipContent, TooltipProvider, TooltipTrigger } from "#/components/ui/tooltip";
import { FlameGraph, useFlameZoom } from "./flame-graph";
import type { FlameFrame } from "./flame-graph";

afterEach(cleanup);

const WHOLE = { startMs: 0, endMs: 1000 };

function frame(
  id: string,
  startMs: number,
  endMs: number | null,
  depth: number,
  parentId: string | null,
): FlameFrame {
  return {
    id,
    parentId,
    name: id,
    atMs: startMs,
    anchor: "start",
    durationMs: endMs === null ? null : endMs - startMs,
    depth,
    fill: { className: "", color: "" },
    isFailed: false,
  };
}

// A turn over the session, two calls inside it, and a step inside the first call.
const TREE = [
  frame("turn", 0, 1000, 0, null),
  frame("read", 0, 400, 1, "turn"),
  frame("edit", 500, 900, 1, "turn"),
  frame("grep", 100, 200, 2, "read"),
];

/** The flame graph with its window and selection held as the timeline holds them. */
function Harness({ frames, children }: { frames: readonly FlameFrame[]; children?: ReactNode }) {
  const byId = new Map(frames.map((item) => [item.id, item]));
  const zoom = useFlameZoom(byId, WHOLE);
  const [selectedId, setSelectedId] = useState<string | null>(null);
  return (
    <>
      {children}
      <FlameGraph
        frames={byId}
        {...zoom}
        sessionStartMs={0}
        selectedId={selectedId}
        onSelect={setSelectedId}
      />
    </>
  );
}

function frameButton(name: string): HTMLElement {
  return screen.getByRole("button", { name: new RegExp(`^${name}, `, "u") });
}

/** The breadcrumb's names, the whole session first. */
function breadcrumb(): string[] {
  return within(screen.getByRole("navigation", { name: "Flame graph zoom" }))
    .getAllByRole("button")
    .map((button) => button.textContent);
}

test("the flame graph draws a session of 150,000 steps", () => {
  const frames = Array.from({ length: 150_000 }, (_, index) =>
    frame(`step-${String(index)}`, 2000 + index, 2001 + index, index % 3, null),
  );
  render(<Harness frames={frames} />);

  expect(screen.getByText("150000 spans over 3 levels")).toBeDefined();
});

test("a click on a frame selects and zooms to it, a second click clears the selection, and Escape zooms out a level", async () => {
  render(<Harness frames={TREE} />);

  fireEvent.click(frameButton("read"));
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session", "read"]));
  expect(frameButton("read").getAttribute("aria-pressed")).toBe("true");
  expect(screen.queryByRole("button", { name: /^edit, /u })).toBeNull();

  fireEvent.click(frameButton("grep"));
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session", "read", "grep"]));

  fireEvent.click(frameButton("grep"));
  expect(frameButton("grep").getAttribute("aria-pressed")).toBe("false");
  expect(breadcrumb()).toEqual(["Whole session", "read", "grep"]);

  fireEvent.keyDown(frameButton("grep"), { key: "Escape" });
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session", "read"]));
  fireEvent.keyDown(frameButton("read"), { key: "Escape" });
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session"]));
  expect(frameButton("edit")).toBeDefined();
});

test("zoom follows new timing evidence and clears when the frame loses its span", () => {
  const later = frame("later", 800, 810, 0, null);
  const running = frame("call", 0, 500, 0, null);
  const { rerender } = render(<Harness frames={[running, later]} />);
  fireEvent.click(frameButton("call"));
  expect(screen.queryByRole("button", { name: /^later, /u })).toBeNull();

  rerender(<Harness frames={[frame("call", 0, 900, 0, null), later]} />);
  expect(frameButton("later")).toBeDefined();
  expect(breadcrumb()).toEqual(["Whole session", "call"]);

  rerender(<Harness frames={[frame("call", 500, 500, 0, null), later]} />);
  expect(breadcrumb()).toEqual(["Whole session"]);
  rerender(<Harness frames={[running, later]} />);
  expect(frameButton("later")).toBeDefined();
  expect(breadcrumb()).toEqual(["Whole session"]);
});

test("the arrows order simultaneous points by id regardless of arrival order", () => {
  render(<Harness frames={[frame("b", 500, 500, 0, null), frame("a", 500, 500, 0, null)]} />);
  const first = frameButton("a");
  first.focus();
  fireEvent.keyDown(first, { key: "ArrowRight" });
  expect(document.activeElement).toBe(frameButton("b"));
});

test("the arrows step along a level and to the frame above or inside", () => {
  render(<Harness frames={TREE} />);
  const press = (key: string) => {
    if (document.activeElement === null) throw new Error("no frame holds the focus");
    fireEvent.keyDown(document.activeElement, { key });
  };

  frameButton("read").focus();
  press("ArrowRight");
  expect(document.activeElement).toBe(frameButton("edit"));
  press("ArrowLeft");
  expect(document.activeElement).toBe(frameButton("read"));
  press("ArrowDown");
  expect(document.activeElement).toBe(frameButton("grep"));
  press("ArrowUp");
  expect(document.activeElement).toBe(frameButton("read"));
  press("ArrowUp");
  expect(document.activeElement).toBe(frameButton("turn"));
});

test.each([0, 1000])(
  "the arrows reach a point at a parent's end from %i ms and return",
  (startMs) => {
    render(
      <Harness
        frames={[frame("turn", startMs, 1000, 0, null), frame("child", 1000, null, 1, "turn")]}
      />,
    );
    const parent = frameButton("turn");
    const child = frameButton("child");
    expect(parent.tabIndex).toBe(0);
    parent.focus();
    fireEvent.keyDown(parent, { key: "ArrowDown" });
    expect(document.activeElement).toBe(child);
    fireEvent.click(child);
    expect(child.getAttribute("aria-pressed")).toBe("true");
    expect(breadcrumb()).toEqual(["Whole session"]);
    fireEvent.keyDown(child, { key: "ArrowUp" });
    expect(document.activeElement).toBe(parent);
  },
);

test("a point shared by two turn boundaries belongs to its own turn", () => {
  render(
    <Harness
      frames={[
        frame("first", 0, 500, 0, null),
        frame("second", 500, 1000, 0, null),
        frame("child", 500, 500, 1, "second"),
        frame("nested", 500, null, 2, "child"),
      ]}
    />,
  );
  const first = frameButton("first");
  const second = frameButton("second");
  const child = frameButton("child");
  first.focus();
  fireEvent.keyDown(first, { key: "ArrowDown" });
  expect(document.activeElement).toBe(first);
  second.focus();
  fireEvent.keyDown(second, { key: "ArrowDown" });
  expect(document.activeElement).toBe(child);
  fireEvent.keyDown(child, { key: "ArrowUp" });
  expect(document.activeElement).toBe(second);
  fireEvent.click(first);
  expect(screen.queryByRole("button", { name: /^child, /u })).toBeNull();
  expect(screen.queryByRole("button", { name: /^nested, /u })).toBeNull();
  fireEvent.keyDown(first, { key: "Escape" });
  fireEvent.click(frameButton("second"));
  expect(frameButton("child")).toBeDefined();
  expect(frameButton("nested")).toBeDefined();
});

test("a turn with no recorded end still leads to its later child", () => {
  render(
    <Harness frames={[frame("turn", 0, null, 0, null), frame("later", 500, 800, 1, "turn")]} />,
  );
  const parent = frameButton("turn");
  parent.focus();
  fireEvent.keyDown(parent, { key: "ArrowDown" });
  expect(document.activeElement).toBe(frameButton("later"));
});

test("ArrowDown skips a span that starts where its parent ends", () => {
  render(
    <Harness frames={[frame("turn", 0, 500, 0, null), frame("later", 500, 800, 1, "turn")]} />,
  );
  const parent = frameButton("turn");
  parent.focus();
  fireEvent.keyDown(parent, { key: "ArrowDown" });
  expect(document.activeElement).toBe(parent);
});

test.each([null, 500])(
  "a click on a point ending at %s selects it without zooming",
  async (endMs) => {
    render(
      <Harness frames={[frame("turn", 0, 1000, 0, null), frame("wait", 500, endMs, 1, "turn")]} />,
    );

    fireEvent.click(frameButton("wait"));

    await waitFor(() => expect(frameButton("wait").getAttribute("aria-pressed")).toBe("true"));
    expect(breadcrumb()).toEqual(["Whole session"]);
    expect(frameButton("turn")).toBeDefined();
  },
);

test("point steps at both ends of the ruler stay selectable without zooming", () => {
  render(
    <Harness frames={[frame("first", 0, null, 0, null), frame("last", 1000, 1000, 0, null)]} />,
  );
  expect(screen.getByRole("button", { name: "first, no end recorded" })).toBeDefined();
  expect(screen.getByRole("button", { name: "last, 0 ms" })).toBeDefined();
  for (const name of ["first", "last"]) {
    fireEvent.click(frameButton(name));
    expect(frameButton(name).getAttribute("aria-pressed")).toBe("true");
    expect(breadcrumb()).toEqual(["Whole session"]);
  }
});

/** Rests the mouse on the button named `name`, as a hover-opened popup waits for. */
function hover(name: string) {
  const trigger = screen.getByRole("button", { name });
  fireEvent.pointerOver(trigger, { pointerType: "mouse" });
  fireEvent.pointerEnter(trigger, { pointerType: "mouse" });
  fireEvent.mouseEnter(trigger);
  fireEvent.mouseMove(trigger);
}

const OVERLAY_TEXT = "What the session cost.";

const ABOUT_COST = (
  <InfoTip label="About cost">
    <p>{OVERLAY_TEXT}</p>
  </InfoTip>
);

/** A dialog opened from state with no trigger, as the shell opens the command palette. */
function UntriggeredDialog() {
  const [isOpen, setIsOpen] = useState(false);
  return (
    <>
      <button type="button" onClick={() => setIsOpen(true)}>
        Search
      </button>
      <Dialog open={isOpen} onOpenChange={setIsOpen}>
        <DialogContent>
          <DialogTitle>Search</DialogTitle>
          <p>{OVERLAY_TEXT}</p>
        </DialogContent>
      </Dialog>
    </>
  );
}

test.each([
  {
    name: "a popover a press opened",
    overlay: ABOUT_COST,
    open: () => fireEvent.click(screen.getByRole("button", { name: "About cost" })),
  },
  { name: "a popover a hover opened", overlay: ABOUT_COST, open: () => hover("About cost") },
  {
    name: "a tooltip",
    overlay: (
      <TooltipProvider>
        <Tooltip>
          <TooltipTrigger>Spent</TooltipTrigger>
          <TooltipContent>{OVERLAY_TEXT}</TooltipContent>
        </Tooltip>
      </TooltipProvider>
    ),
    open: () => hover("Spent"),
  },
  {
    name: "a menu",
    overlay: (
      <DropdownMenu>
        <DropdownMenuTrigger>Actions</DropdownMenuTrigger>
        <DropdownMenuContent>
          <DropdownMenuItem>{OVERLAY_TEXT}</DropdownMenuItem>
        </DropdownMenuContent>
      </DropdownMenu>
    ),
    open: () => fireEvent.click(screen.getByRole("button", { name: "Actions" })),
  },
  {
    name: "a dialog opened without a trigger",
    overlay: <UntriggeredDialog />,
    open: () => fireEvent.click(screen.getByRole("button", { name: "Search" })),
  },
])("the Escape that closes $name leaves the zoom as it is", async ({ overlay, open }) => {
  render(<Harness frames={TREE}>{overlay}</Harness>);
  fireEvent.click(frameButton("read"));
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session", "read"]));
  frameButton("read").focus();

  open();
  expect(await screen.findByText(OVERLAY_TEXT, {}, { timeout: 1000 })).toBeDefined();
  fireEvent.keyDown(document.activeElement ?? document.body, { key: "Escape" });

  await waitFor(() => expect(screen.queryByText(OVERLAY_TEXT)).toBeNull());
  expect(breadcrumb()).toEqual(["Whole session", "read"]);
});

test("with no popup open, Escape zooms out a level wherever the focus is", async () => {
  render(<Harness frames={TREE}>{ABOUT_COST}</Harness>);
  fireEvent.click(frameButton("read"));
  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session", "read"]));

  fireEvent.keyDown(document.body, { key: "Escape" });

  await waitFor(() => expect(breadcrumb()).toEqual(["Whole session"]));
});
