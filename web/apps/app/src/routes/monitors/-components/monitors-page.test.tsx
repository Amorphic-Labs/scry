import { getListMutesUrl, getUnmuteMutationKey } from "@scry/api/endpoints/attention/attention";
import {
  getInboxMockHandler,
  getListMutesMockHandler,
  getMuteMockHandler,
  getUnmuteMockHandler,
} from "@scry/api/endpoints/attention/attention.msw";
import {
  getListActivityMockHandler,
  getListAlertsMockHandler,
  getListMonitorsMockHandler,
  getResetMonitorMockHandler,
  getPatchMonitorMockHandler,
} from "@scry/api/endpoints/monitors/monitors.msw";
import {
  getListActivityUrl,
  getListAlertsUrl,
  getPatchMonitorUrl,
} from "@scry/api/endpoints/monitors/monitors";
import { getListMetricsMockHandler } from "@scry/api/endpoints/metrics/metrics.msw";
import { MonitorPatch, NewMute } from "@scry/api/model";
import type { InboxMuteOutput, MonitorOutput } from "@scry/api/model";
import { RouterProvider, createMemoryHistory } from "@tanstack/react-router";
import {
  cleanup,
  configure,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { http, HttpResponse } from "msw";
import { shellHandlers } from "#/test-shell";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test, vi } from "vite-plus/test";
import { formatAxisMoment } from "#/components/charts/format";
import { alertItem } from "#/lib/inbox-fixtures";
import { DAY_MS } from "#/lib/time-range";
import { getRouter } from "#/router";
import {
  activityFixture,
  firingFixture,
  monitorFixture,
  snoozedFixture,
  stateFixture,
} from "#/lib/monitor-fixtures";

const server = setupServer(...shellHandlers);

/** The problem a request that failed on the server answers. */
const INTERNAL_PROBLEM = {
  type: "/problems/internal",
  title: "Internal error",
  status: 500,
  detail: null,
} as const;

// Each test renders the whole app and loads the page's chunk, which takes seconds on a busy machine.
const RENDER_TIMEOUT = { timeout: 20_000 };
configure({ asyncUtilTimeout: 15_000 });

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  server.events.removeAllListeners();
  vi.useRealTimers();
});
afterAll(() => {
  server.close();
});

const tools = monitorFixture("00000000-0000-4000-8000-000000000001", "Tool failing");
const looping = monitorFixture("00000000-0000-4000-8000-000000000002", "Agent looping");
const disk = monitorFixture("00000000-0000-4000-8000-000000000003", "Data disk low", {
  category: "resource",
});

/** Serves the page's reads over `monitors`, whose states the server keeps as the page edits them. */
function servePage(monitors: MonitorOutput[], mutes: () => InboxMuteOutput[] = () => []) {
  server.use(
    getListMetricsMockHandler({ metrics: [], time_zones: ["UTC"] }),
    getInboxMockHandler({ items: [] }),
    getListMonitorsMockHandler(() => ({ monitors })),
    getListAlertsMockHandler(() => ({
      alerts: [
        firingFixture(tools, "critical", 1),
        ...monitors
          .filter((monitor) => monitor.id !== tools.id)
          .map((monitor) =>
            monitor.disabled_until === null
              ? stateFixture(monitor, monitor.is_enabled ? "ok" : "disabled")
              : snoozedFixture(monitor, monitor.disabled_until),
          ),
      ],
    })),
    getListActivityMockHandler({
      monitors: [
        activityFixture(
          tools,
          [{ kind: "crossing", severity: "critical" }, { kind: "ok" }],
          [0, 0, 0, 0, 0, 1, 2],
        ),
        activityFixture(looping, [{ kind: "failed" }, { kind: "no_data" }]),
        activityFixture(disk, [{ kind: "ok" }]),
      ],
    }),
    getListMutesMockHandler(() => ({ mutes: mutes() })),
  );
}

/**
 * Serves the page over `initial`, keeping each switch and snooze the page saves. It returns the
 * bodies the page sent, which name only the field a change sets.
 */
function serveChanges(initial: MonitorOutput[]): unknown[] {
  let monitors = initial;
  const sent: unknown[] = [];
  servePage(monitors);
  server.use(
    getPatchMonitorMockHandler(async ({ request, params }) => {
      const body: unknown = await request.json();
      sent.push(body);
      const { is_enabled, disabled_until } = MonitorPatch.parse(body);
      monitors = monitors.map((monitor) =>
        monitor.id === params.monitorId
          ? {
              ...monitor,
              is_enabled: is_enabled ?? monitor.is_enabled,
              disabled_until:
                disabled_until === undefined ? monitor.disabled_until : disabled_until,
            }
          : monitor,
      );
      servePage(monitors);
      const changed = monitors.find((monitor) => monitor.id === params.monitorId);
      if (changed === undefined) throw new Error(`no monitor ${params.monitorId}`);
      return changed;
    }),
  );
  return sent;
}

function renderSettings(router = getRouter(), path = "/monitors") {
  router.update({
    ...router.options,
    history: createMemoryHistory({ initialEntries: [path] }),
  });
  // The root route renders the whole document, so it mounts on `document` as in the browser.
  render(<RouterProvider router={router} />, { container: document });
}

/**
 * A matcher for the page's summary line reading `text`: its numbers sit in spans of their own, so
 * the line matches as a whole.
 */
function summary(text: string): (content: string, element: Element | null) => boolean {
  // The line itself, not a wrapper around it.
  return (_, element) =>
    element?.textContent === text &&
    [...element.children].every((child) => child.textContent !== text);
}

/** Whether `control` refuses input, as a native or an ARIA control says it. */
function isDisabled(control: HTMLElement): boolean {
  return control.hasAttribute("disabled") || control.getAttribute("aria-disabled") === "true";
}

/** The monitors table's row whose name links to monitor `name`; a mute names it unlinked. */
async function rowOf(name: string): Promise<HTMLElement> {
  const row = (await screen.findByRole("link", { name })).closest("tr");
  if (row === null) throw new Error(`no row names ${name}`);
  return row;
}

/** The mute's unmute button, named for what it mutes, such as `monitor Tool failing`. */
function unmuteOf(muted: string): Promise<HTMLElement> {
  return screen.findByRole("button", { name: `Unmute ${muted}` });
}

/** The mutes table's row of the mute of `muted`, such as `monitor Tool failing`. */
async function muteRowOf(muted: string): Promise<HTMLElement> {
  const row = (await unmuteOf(muted)).closest("tr");
  if (row === null) throw new Error(`no mute row for ${muted}`);
  return row;
}

test(
  "each monitor's row says where it stands, and the filters narrow to what needs a look",
  RENDER_TIMEOUT,
  async () => {
    servePage([tools, looping, disk]);
    renderSettings();

    expect(within(await rowOf("Tool failing")).getByText("Firing")).toBeTruthy();
    expect(within(await rowOf("Agent looping")).getByText("Query failed")).toBeTruthy();
    expect(within(await rowOf("Data disk low")).getByText("OK")).toBeTruthy();
    // Heading navigation starts at the page's own name, as on every page.
    expect(screen.getByRole("heading", { level: 1, name: "Monitors" })).toBeTruthy();
    expect(
      within(await rowOf("Tool failing")).getByText(
        /3 firings in 7 days; 2 recent runs, 1 crossed, 0 failed/u,
      ),
    ).toBeTruthy();
    // Its firings over the last 7 days, 1 and 2 on the latest two, total 3.
    expect(within(await rowOf("Tool failing")).getByText("3")).toBeTruthy();
    expect(screen.getByText(summary("1 firing, 1 failing, 3 of 3 monitors on"))).toBeTruthy();

    // The State facet's Firing holds the firing and the failed monitors, 2 of the 3.
    fireEvent.click(
      within(await screen.findByRole("region", { name: "State" })).getByRole("checkbox", {
        name: "Firing",
      }),
    );
    expect(await screen.findByText("Tool failing")).toBeTruthy();
    expect(screen.queryByText("Data disk low")).toBeNull();
  },
);

test("the URL holds the table's sort, and a reload restores it", RENDER_TIMEOUT, async () => {
  servePage([tools, looping, disk]);
  const router = getRouter();
  renderSettings(router);

  fireEvent.click(await screen.findByRole("button", { name: /Fired, 7 d/u }));
  await waitFor(() => {
    expect(router.state.location.search).toMatchObject({
      sort: "fired",
      direction: "descending",
    });
  });
  // The sort replaces the entry, so Back leaves the page rather than undoing it.
  expect(router.history.length).toBe(1);
  cleanup();

  renderSettings(router, "/monitors?sort=fired&direction=descending");
  const header = await screen.findByRole("columnheader", { name: /Fired, 7 d/u });
  expect(header.getAttribute("aria-sort")).toBe("descending");
});

test(
  "without the runs read, the table says a failed last run can't show",
  RENDER_TIMEOUT,
  async () => {
    servePage([tools, looping, disk]);
    server.use(
      http.get(`*${getListActivityUrl()}`, () =>
        HttpResponse.json(INTERNAL_PROBLEM, { status: 500 }),
      ),
    );
    renderSettings();

    // Agent looping's last run failed, which only the runs read says, so its row reads OK.
    expect(within(await rowOf("Agent looping")).getByText("OK")).toBeTruthy();
    expect(
      await screen.findByRole("button", { name: /a monitor whose last run failed reads OK/u }),
    ).toBeTruthy();
  },
);

test(
  "while the runs read loads, the table waits for it rather than call a failed last run OK",
  RENDER_TIMEOUT,
  async () => {
    servePage([tools, looping, disk], () => [
      {
        subject: { kind: "monitor", id: looping.id },
        muted_at: "2026-01-01T00:00:00Z",
        muted_until: null,
      },
    ]);
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    let isAlertsAnswered = false;
    server.events.on("response:mocked", ({ request }) => {
      if (new URL(request.url).pathname === getListAlertsUrl()) isAlertsAnswered = true;
    });
    // Once released, the handler answers nothing, so the read falls through to `servePage`'s.
    server.use(
      http.get(`*${getListActivityUrl()}`, async () => {
        await released;
      }),
    );
    const router = getRouter();
    renderSettings(router);

    // The mutes list names the monitor once the monitors read lands.
    await unmuteOf("monitor Agent looping");
    await waitFor(() => {
      expect(isAlertsAnswered).toBe(true);
    });
    // Only the response held above should still be pending.
    await waitFor(() => {
      expect(router.options.context.queryClient.isFetching()).toBe(1);
    });
    expect(screen.getByText("Loading Monitors by state")).toBeTruthy();
    expect(screen.queryByRole("switch", { name: "Agent looping runs" })).toBeNull();

    release();
    expect(within(await rowOf("Agent looping")).getByText("Query failed")).toBeTruthy();
    expect(screen.getByText(summary("1 firing, 1 failing, 3 of 3 monitors on"))).toBeTruthy();
  },
);

test(
  "each monitor's name opens its overview, and New monitor opens a new editor",
  RENDER_TIMEOUT,
  async () => {
    servePage([tools, looping, disk]);
    renderSettings();

    const name = within(await rowOf("Tool failing")).getByRole("link", { name: "Tool failing" });
    expect(name.getAttribute("href")).toBe(`/monitors/${tools.id}`);
    expect(screen.getByRole("button", { name: "New monitor" }).getAttribute("href")).toBe(
      "/monitors/new?kind=threshold",
    );
  },
);

test("a snoozed monitor's row names the day its snooze ends", RENDER_TIMEOUT, async () => {
  servePage([tools, looping, { ...disk, disabled_until: "2026-01-08T09:00:00Z" }]);
  renderSettings();

  // A snooze of a day or more ends on a later day, so the day comes before the time: "8 Thu, 09:00".
  expect(
    await within(await rowOf("Data disk low")).findByText(
      /^Snoozed until \d{1,2} [A-Z][a-z]{2}, \d{2}:\d{2}$/u,
    ),
  ).toBeTruthy();
});

test("turning a monitor off saves it and shows it off", RENDER_TIMEOUT, async () => {
  const sent = serveChanges([tools, looping, disk]);
  renderSettings();

  fireEvent.click(await screen.findByRole("switch", { name: "Data disk low runs" }));
  expect(await within(await rowOf("Data disk low")).findByText("Off")).toBeTruthy();
  expect(
    within(await rowOf("Data disk low")).getByText("Not running, so no runs or firings"),
  ).toBeTruthy();
  expect(screen.getByText(summary("1 firing, 1 failing, 2 of 3 monitors on"))).toBeTruthy();
  expect(sent).toEqual([{ is_enabled: false }]);
});

test("snoozing a monitor saves when its snooze ends and shows it", RENDER_TIMEOUT, async () => {
  // Only the clock the snooze's end is measured on is fixed.
  const nowMs = Date.parse("2026-01-01T00:30:00Z");
  vi.useFakeTimers({ toFake: ["Date"] });
  vi.setSystemTime(nowMs);
  const sent = serveChanges([tools, looping, disk]);
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Actions for Data disk low" }));
  fireEvent.click(await screen.findByRole("menuitem", { name: "Snooze for 24 hours" }));
  const until = formatAxisMoment(nowMs + DAY_MS, 7 * DAY_MS);
  expect(
    await within(await rowOf("Data disk low")).findByText(`Snoozed until ${until}`),
  ).toBeTruthy();
  expect(sent).toEqual([{ disabled_until: new Date(nowMs + DAY_MS).toISOString() }]);
});

test(
  "waking a snoozed monitor clears its snooze and shows it running",
  RENDER_TIMEOUT,
  async () => {
    const sent = serveChanges([
      tools,
      looping,
      { ...disk, disabled_until: "2026-01-08T09:00:00Z" },
    ]);
    renderSettings();

    fireEvent.click(await screen.findByRole("button", { name: "Actions for Data disk low" }));
    expect(screen.queryByRole("menuitem", { name: "Snooze for 1 hour" })).toBeNull();
    fireEvent.click(await screen.findByRole("menuitem", { name: "Wake now" }));
    expect(await within(await rowOf("Data disk low")).findByText("OK")).toBeTruthy();
    expect(sent).toEqual([{ disabled_until: null }]);
  },
);

test(
  "only an edited built-in monitor offers its defaults back, and taking them restores it",
  RENDER_TIMEOUT,
  async () => {
    const edited: MonitorOutput = {
      ...disk,
      name: "My disk check",
      origin: { kind: "builtin", is_edited: true, scope: "tenant" },
    };
    const yours = monitorFixture("00000000-0000-4000-8000-000000000004", "My monitor", {
      isCustom: true,
    });
    servePage([tools, looping, edited, yours]);
    server.use(
      getResetMonitorMockHandler(() => {
        servePage([tools, looping, disk, yours]);
        return disk;
      }),
    );
    renderSettings();
    const actionsOf = async (name: string) => {
      const trigger = await screen.findByRole("button", { name: `Actions for ${name}` });
      await waitFor(() => {
        expect(isDisabled(trigger)).toBe(false);
      });
      fireEvent.click(trigger);
      return screen.findByRole("menu");
    };
    // Each menu closes before the next opens, so `findByRole("menu")` finds one.
    const expectNoReset = async (name: string) => {
      const menu = await actionsOf(name);
      expect(within(menu).queryByRole("menuitem", { name: "Reset to default" })).toBeNull();
      fireEvent.keyDown(menu, { key: "Escape" });
      await waitFor(() => {
        expect(screen.queryByRole("menu")).toBeNull();
      });
    };

    await expectNoReset("Agent looping");
    await expectNoReset("My monitor");
    fireEvent.click(
      within(await actionsOf("My disk check")).getByRole("menuitem", { name: "Reset to default" }),
    );
    expect(await screen.findByText("Data disk low")).toBeTruthy();
    await expectNoReset("Data disk low");
  },
);

test(
  "a row's controls wait for its change to save, whatever another row changes meanwhile",
  RENDER_TIMEOUT,
  async () => {
    let monitors = [tools, looping, disk];
    servePage(monitors);
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      getPatchMonitorMockHandler(async ({ request, params }) => {
        const body = MonitorPatch.parse(await request.json());
        await released;
        monitors = monitors.map((monitor) =>
          monitor.id === params["monitorId"]
            ? { ...monitor, is_enabled: body.is_enabled ?? monitor.is_enabled }
            : monitor,
        );
        servePage(monitors);
        return monitors.find((monitor) => monitor.id === params["monitorId"]) ?? disk;
      }),
    );
    renderSettings();

    fireEvent.click(await screen.findByRole("switch", { name: "Data disk low runs" }));
    await waitFor(() => {
      expect(isDisabled(screen.getByRole("switch", { name: "Data disk low runs" }))).toBe(true);
    });
    // The row's own change shows before another starts on it.
    expect(isDisabled(screen.getByRole("button", { name: "Actions for Data disk low" }))).toBe(
      true,
    );

    fireEvent.click(screen.getByRole("switch", { name: "Agent looping runs" }));
    await waitFor(() => {
      expect(isDisabled(screen.getByRole("switch", { name: "Agent looping runs" }))).toBe(true);
    });
    expect(isDisabled(screen.getByRole("switch", { name: "Data disk low runs" }))).toBe(true);

    release();
    expect(await within(await rowOf("Data disk low")).findByText("Off")).toBeTruthy();
    expect(await within(await rowOf("Agent looping")).findByText("Off")).toBeTruthy();
  },
);

test(
  "a change that fails says so, though another row's change saves meanwhile",
  RENDER_TIMEOUT,
  async () => {
    serveChanges([tools, looping, disk]);
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      http.patch(`*${getPatchMonitorUrl(disk.id)}`, async () => {
        await released;
        return HttpResponse.json(INTERNAL_PROBLEM, { status: 500 });
      }),
    );
    renderSettings();

    fireEvent.click(await screen.findByRole("switch", { name: "Data disk low runs" }));
    await waitFor(() => {
      expect(isDisabled(screen.getByRole("switch", { name: "Data disk low runs" }))).toBe(true);
    });
    expect(
      screen.getByRole("switch", { name: "Data disk low runs" }).getAttribute("aria-checked"),
    ).toBe("false");
    fireEvent.click(screen.getByRole("switch", { name: "Agent looping runs" }));
    expect(await within(await rowOf("Agent looping")).findByText("Off")).toBeTruthy();

    release();
    expect((await screen.findByRole("alert")).textContent).toBe("Couldn't save: Internal error");
    expect(
      screen.getByRole("switch", { name: "Data disk low runs" }).getAttribute("aria-checked"),
    ).toBe("true");
    expect(within(await rowOf("Data disk low")).getByText("OK")).toBeTruthy();
  },
);

test("the mutes list names what each mutes and lifts one in place", RENDER_TIMEOUT, async () => {
  let mutes: InboxMuteOutput[] = [
    {
      subject: { kind: "monitor", id: tools.id },
      muted_at: "2026-01-01T00:00:00Z",
      muted_until: null,
    },
    {
      subject: { kind: "tool", id: "claude-code/Bash" },
      muted_at: "2026-01-01T00:00:00Z",
      muted_until: "2026-01-02T00:00:00Z",
    },
  ];
  servePage([tools, looping, disk], () => mutes);
  server.use(
    getUnmuteMockHandler(({ request }) => {
      const { searchParams } = new URL(request.url);
      mutes = mutes.filter(
        ({ subject }) =>
          subject.kind !== searchParams.get("kind") || subject.id !== searchParams.get("id"),
      );
    }),
  );
  renderSettings();

  const muted = await muteRowOf("monitor Tool failing");
  expect(within(muted).getByText("For good")).toBeTruthy();
  fireEvent.click(await unmuteOf("monitor Tool failing"));
  await waitFor(() => {
    expect(screen.queryByRole("button", { name: "Unmute monitor Tool failing" })).toBeNull();
  });
  // The other mute stays.
  expect(within(await muteRowOf("tool Bash")).getByText("Bash")).toBeTruthy();
});

test(
  "lifting a mute shows only its own row busy, though another kind shares its id",
  RENDER_TIMEOUT,
  async () => {
    const mutes: InboxMuteOutput[] = [
      {
        subject: { kind: "mcp_server", id: "github" },
        muted_at: "2026-01-01T00:00:00Z",
        muted_until: null,
      },
      {
        subject: { kind: "skill", id: "github" },
        muted_at: "2026-01-01T00:00:00Z",
        muted_until: null,
      },
    ];
    servePage([tools, looping, disk], () => mutes);
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    server.use(
      getUnmuteMockHandler(async () => {
        await released;
      }),
    );
    renderSettings();

    fireEvent.click(await unmuteOf("MCP server github"));
    await waitFor(async () => {
      expect(isDisabled(await unmuteOf("MCP server github"))).toBe(true);
    });
    expect(isDisabled(await unmuteOf("skill github"))).toBe(false);
    release();
  },
);

test(
  "a failed unmute stays busy until it answers and says so, though another mute lifts meanwhile",
  RENDER_TIMEOUT,
  async () => {
    let mutes: InboxMuteOutput[] = [
      {
        subject: { kind: "monitor", id: tools.id },
        muted_at: "2026-01-01T00:00:00Z",
        muted_until: null,
      },
      {
        subject: { kind: "tool", id: "claude-code/Bash" },
        muted_at: "2026-01-01T00:00:00Z",
        muted_until: null,
      },
    ];
    servePage([tools, looping, disk], () => mutes);
    let release = () => {};
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    // An unmute deletes at the mutes list's URL, naming the mute in its query.
    server.use(
      http.delete(`*${getListMutesUrl()}`, async ({ request }) => {
        const kind = new URL(request.url).searchParams.get("kind");
        if (kind === "monitor") {
          await released;
          return HttpResponse.json(INTERNAL_PROBLEM, { status: 500 });
        }
        mutes = mutes.filter(({ subject }) => subject.kind !== kind);
        return new HttpResponse(null, { status: 204 });
      }),
    );
    renderSettings();

    fireEvent.click(await unmuteOf("monitor Tool failing"));
    await waitFor(async () => {
      expect(isDisabled(await unmuteOf("monitor Tool failing"))).toBe(true);
    });
    fireEvent.click(await unmuteOf("tool Bash"));
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: "Unmute tool Bash" })).toBeNull();
    });
    expect(isDisabled(await unmuteOf("monitor Tool failing"))).toBe(true);

    release();
    expect((await screen.findByRole("alert")).textContent).toBe("Couldn't unmute: Internal error");
    expect(isDisabled(await unmuteOf("monitor Tool failing"))).toBe(false);
  },
);

test("the Firing panel lists every firing alert, past Home's 6", RENDER_TIMEOUT, async () => {
  servePage([tools, looping, disk]);
  server.use(
    getInboxMockHandler({
      items: Array.from({ length: 7 }, (_, index) => alertItem(index + 1, "warning")),
    }),
  );
  renderSettings();

  const panel = (await screen.findByRole("heading", { name: "Firing" })).closest("section");
  if (panel === null) throw new Error("the Firing heading has no panel");
  await within(panel).findByText("7 alerts firing");
  expect(within(panel).getAllByRole("row").slice(1)).toHaveLength(7);
  expect(within(panel).queryByRole("link", { name: "All in Monitors" })).toBeNull();
});

test(
  "muting a firing alert from the Firing panel lists the mute in Mutes at once",
  RENDER_TIMEOUT,
  async () => {
    let mutes: InboxMuteOutput[] = [];
    servePage([tools, looping, disk], () => mutes);
    server.use(
      getInboxMockHandler({ items: [alertItem(1, "critical")] }),
      getMuteMockHandler(async ({ request }) => {
        const { subject, muted_until: mutedUntil } = NewMute.parse(await request.json());
        mutes = [{ subject, muted_at: "2026-01-01T00:00:00Z", muted_until: mutedUntil }];
      }),
    );
    renderSettings();
    await screen.findByText("0 active");

    fireEvent.click(
      await screen.findByRole("button", {
        name: "Agent stuck, tool_call_id call1, session Fix the build",
      }),
    );
    fireEvent.click(await screen.findByRole("button", { name: "Mute" }));
    const [forGood] = await screen.findAllByRole("menuitem", { name: "For good" });
    if (forGood === undefined) throw new Error("the mute menu has no For good");
    fireEvent.click(forGood);

    // The Mutes panel polls every 30 s, so only the mute's own refetch shows it this soon.
    expect(await screen.findByText("1 active", undefined, { timeout: 5000 })).toBeTruthy();
  },
);

test("an unmute that failed before the page opened doesn't show", RENDER_TIMEOUT, async () => {
  const subject = { kind: "monitor", id: tools.id } as const;
  servePage([tools, looping, disk], () => [
    { subject, muted_at: "2026-01-01T00:00:00Z", muted_until: null },
  ]);
  // The inbox sheet's unmute shares the page's key and stays cached after the sheet closes.
  const router = getRouter();
  const { queryClient } = router.options.context;
  queryClient.getMutationCache().build(
    queryClient,
    { mutationKey: getUnmuteMutationKey() },
    {
      context: undefined,
      data: undefined,
      error: Object.assign(new Error("the scry API answered 500"), { info: INTERNAL_PROBLEM }),
      failureCount: 1,
      failureReason: null,
      isPaused: false,
      status: "error",
      variables: { params: subject },
      submittedAt: Date.now() - 60_000,
    },
  );
  renderSettings(router);

  expect(await muteRowOf("monitor Tool failing")).toBeTruthy();
  expect(screen.queryByRole("alert")).toBeNull();
});

test(
  "a mute names a time past two weeks away by its month, and a nearer one by its weekday",
  RENDER_TIMEOUT,
  async () => {
    // Only the clock the mutes' times are read against is fixed.
    vi.useFakeTimers({ toFake: ["Date"] });
    vi.setSystemTime(Date.parse("2026-11-08T12:00:00Z"));
    const weeksAgo = "2026-10-01T09:00:00Z";
    const daysAgo = "2026-11-05T09:00:00Z";
    const inDays = "2026-11-10T09:00:00Z";
    servePage([tools, looping, disk], () => [
      { subject: { kind: "monitor", id: tools.id }, muted_at: weeksAgo, muted_until: null },
      { subject: { kind: "monitor", id: disk.id }, muted_at: daysAgo, muted_until: inDays },
    ]);
    renderSettings();

    const forGood = within(await muteRowOf("monitor Tool failing"));
    expect(forGood.getByText(formatAxisMoment(Date.parse(weeksAgo), 30 * DAY_MS))).toBeTruthy();
    const timed = within(await muteRowOf("monitor Data disk low"));
    expect(timed.getByText(formatAxisMoment(Date.parse(daysAgo), DAY_MS))).toBeTruthy();
    expect(timed.getByText(formatAxisMoment(Date.parse(inDays), DAY_MS))).toBeTruthy();
  },
);
