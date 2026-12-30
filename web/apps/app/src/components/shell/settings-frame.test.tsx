import {
  RouterProvider,
  createMemoryHistory,
  createRootRoute,
  createRoute,
  createRouter,
} from "@tanstack/react-router";
import {
  act,
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import MonitorIcon from "lucide-react/icons/monitor";
import { afterEach, expect, onTestFinished, test, vi } from "vite-plus/test";
import { SettingsFrame } from "./settings-frame";
import { APPEARANCE_KEY, setAppearance } from "#/lib/appearance";
import { mountChart } from "#/components/charts/echarts-engine";

// happy-dom has no canvas; Appearance's chart preview mounts the engine once its chunk loads, which
// a busy run reaches within a test, so it's replaced as in the page tests.
vi.mock(import("#/components/charts/echarts-engine"));
vi.mocked(mountChart).mockReturnValue({
  setOption: () => undefined,
  dispose: () => undefined,
  showTipAt: () => undefined,
  hideTip: () => undefined,
});

// The router renders each section after a navigation, which takes longer than the default wait
// when the suite's other files share the cores, as the page tests allow for.
configure({ asyncUtilTimeout: 15_000 });

afterEach(() => {
  cleanup();
  localStorage.clear();
  vi.restoreAllMocks();
});

function Monitors() {
  return <p>Notify after 3 failures</p>;
}

async function renderSettings(path = "/settings") {
  const root = createRootRoute();
  const settings = createRoute({
    getParentRoute: () => root,
    path: "/settings",
    component: () => (
      <SettingsFrame
        features={[
          {
            id: "alerts",
            settingsSections: [{ title: "Monitors", icon: MonitorIcon, component: Monitors }],
          },
        ]}
      />
    ),
  });
  const router = createRouter({
    routeTree: root.addChildren([settings]),
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  render(<RouterProvider router={router} />);
  await screen.findByRole("navigation", { name: "Settings sections" });
  return router;
}

test("the list names Appearance first, then each feature's section, and shows one at a time", async () => {
  const router = await renderSettings();

  const links = screen.getAllByRole("link").map((link) => link.textContent);
  expect(links).toEqual(["Appearance", "Monitors"]);
  expect(screen.getByRole("region", { name: "Appearance" })).toBeTruthy();
  expect(screen.queryByText("Notify after 3 failures")).toBeNull();

  fireEvent.click(screen.getByRole("link", { name: "Monitors" }));

  expect((await screen.findByRole("region", { name: "Monitors" })).textContent).toContain(
    "Notify after 3 failures",
  );
  expect(screen.getByRole("link", { name: "Monitors" }).getAttribute("aria-current")).toBe("page");
  expect(screen.queryByRole("region", { name: "Appearance" })).toBeNull();
  expect(router.state.location.hash).toBe("alerts-monitors");
});

test("the address's fragment opens its section, and a link to another while here switches to it", async () => {
  const router = await renderSettings("/settings#alerts-monitors");

  expect(screen.getByText("Notify after 3 failures")).toBeTruthy();

  await act(() => router.navigate({ to: "/settings", hash: "appearance" }));
  await waitFor(() => expect(screen.getByRole("region", { name: "Appearance" })).toBeTruthy());
  expect(screen.queryByText("Notify after 3 failures")).toBeNull();
});

test("a switch that leaves every preset marks the chart style custom", async () => {
  await renderSettings();

  const points = screen.getByRole("group", { name: "Points" });
  const pressed = within(points).getByRole("button", { pressed: true }).textContent;
  fireEvent.click(within(points).getByRole("button", { name: pressed === "On" ? "Off" : "On" }));

  expect(screen.getByRole("button", { name: "Custom" }).getAttribute("aria-pressed")).toBe("true");
});

test("single-key shortcuts start on, and Off keeps them off in this browser", async () => {
  onTestFinished(() => setAppearance({ hasSingleKeyShortcuts: true }));
  await renderSettings();

  const shortcuts = screen.getByRole("group", { name: "Single-key shortcuts" });
  expect(within(shortcuts).getByRole("button", { pressed: true }).textContent).toBe("On");
  fireEvent.click(within(shortcuts).getByRole("button", { name: "Off" }));

  expect(within(shortcuts).getByRole("button", { pressed: true }).textContent).toBe("Off");
  expect(JSON.parse(localStorage.getItem(APPEARANCE_KEY) ?? "null")).toMatchObject({
    hasSingleKeyShortcuts: false,
  });
});
