import {
  getCreatePersonMockHandler,
  getGetSharedAccountsMockHandler,
  getListPeopleMockHandler,
  getPutPersonMockHandler,
  getPutSharedAccountsMockHandler,
} from "@scry/api/endpoints/usage-cost/usage-cost.msw";
import {
  getCreatePersonUrl,
  getDeletePersonUrl,
  getGetSharedAccountsUrl,
  getListPeopleUrl,
} from "@scry/api/endpoints/usage-cost/usage-cost";
import type { Person } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { UsageCostSettings } from "./usage-cost-settings";

// No shared accounts, unless a test serves its own.
const server = setupServer(getGetSharedAccountsMockHandler({ accounts: [] }));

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

/** A gate a mock response waits on until `release`, to look at the form while its save runs. */
function heldResponse(): { held: Promise<void>; release: () => void } {
  let release = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  return { held, release: () => release() };
}

/** A 500 problem, as the API answers when its store is down. */
function storeDown() {
  return HttpResponse.json(
    { type: "/problems/internal", title: "Server error", status: 500, detail: "store down" },
    { status: 500, headers: { "content-type": "application/problem+json" } },
  );
}

const ADA: Person = {
  id: "0190f1d2-6a3b-7c4d-8e5f-000000000001",
  name: "Ada",
  identities: [{ identity_kind: "email", identity: "ada@example.com" }],
};
/** The host Ops holds, as the API stores a host id. */
const OPS_HOST = "0190f1d2-6a3b-7c4d-8e5f-0000000000aa";
const OPS: Person = {
  id: "0190f1d2-6a3b-7c4d-8e5f-000000000002",
  name: "Ops",
  identities: [{ identity_kind: "host", identity: OPS_HOST }],
};

/** Two people: Ada by her email, and Ops by a host. */
const ADA_AND_OPS = getListPeopleMockHandler({ items: [ADA, OPS] });

function renderSettings() {
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <UsageCostSettings />
    </QueryClientProvider>,
  );
}

test("shows a 422's field errors on the person form's fields", async () => {
  server.use(
    getListPeopleMockHandler({ items: [] }),
    http.post(`*${getCreatePersonUrl()}`, () =>
      HttpResponse.json(
        {
          type: "/problems/validation",
          title: "Invalid body",
          status: 422,
          detail: null,
          errors: [
            { field: "/name", message: "Name is too long" },
            { field: "/identities/0/identity", message: "must be a host id" },
          ],
        },
        { status: 422, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  renderSettings();

  // The form opens once the people have loaded.
  await screen.findByText("No people yet");
  fireEvent.click(screen.getByRole("button", { name: "Add person" }));
  const name = screen.getByRole("textbox", { name: "Name" });
  fireEvent.change(name, { target: { value: "Ada" } });
  fireEvent.click(screen.getByRole("button", { name: "Host" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Host" }), {
    target: { value: "not a host" },
  });
  fireEvent.submit(name);

  await screen.findByText("Name is too long");
  expect(name.getAttribute("aria-invalid")).toBe("true");
  const identity = within(screen.getByRole("list", { name: "Identities" })).getByRole("listitem");
  expect(identity.textContent).toContain("must be a host id");
});

test("adds a person with each identity, the one still typed included", async () => {
  const sentBodies: unknown[] = [];
  server.use(
    getListPeopleMockHandler({ items: [] }),
    getCreatePersonMockHandler(async ({ request }) => {
      sentBodies.push(await request.json());
      return { ...ADA, name: "Grace", identities: [] };
    }),
  );
  renderSettings();

  // The form opens once the people have loaded.
  await screen.findByText("No people yet");
  fireEvent.click(screen.getByRole("button", { name: "Add person" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Name" }), { target: { value: "Grace" } });
  fireEvent.click(screen.getByRole("button", { name: "Host" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Host" }), {
    target: { value: "build-02" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Add identity" }));
  fireEvent.click(screen.getByRole("button", { name: "Email" }));
  const email = screen.getByRole("textbox", { name: "Email" });
  fireEvent.change(email, { target: { value: "grace@example.com" } });
  fireEvent.submit(email);

  await waitFor(() => {
    expect(sentBodies).toEqual([
      {
        name: "Grace",
        identities: [
          { identity_kind: "host", identity: "build-02" },
          { identity_kind: "email", identity: "grace@example.com" },
        ],
      },
    ]);
  });
  await waitFor(() => {
    expect(screen.queryByRole("form", { name: "Add a person" })).toBeNull();
  });
});

test("renames a person and moves another's identity to them, merging the two, however its host id is typed", async () => {
  const sent: Array<{ path: string; body: unknown }> = [];
  server.use(
    ADA_AND_OPS,
    getPutPersonMockHandler(async ({ request }) => {
      sent.push({ path: new URL(request.url).pathname, body: await request.json() });
      return ADA;
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Change Ada" }));
  const name = screen.getByRole("textbox", { name: "Name" });
  fireEvent.change(name, { target: { value: "Ada Lovelace" } });
  fireEvent.click(screen.getByRole("button", { name: "Host" }));
  const host = screen.getByRole("textbox", { name: "Host" });
  fireEvent.change(host, { target: { value: OPS_HOST.toUpperCase() } });
  fireEvent.keyDown(host, { key: "Enter" });

  const identities = screen.getByRole("list", { name: "Identities" });
  expect(
    within(identities)
      .getAllByRole("listitem")
      .map((item) => item.textContent),
  ).toEqual(["Emailada@example.com", `Host${OPS_HOST}moves from Ops`]);
  fireEvent.submit(name);

  await waitFor(() => {
    expect(sent).toEqual([
      {
        path: `/api/v0/people/${ADA.id}`,
        body: {
          name: "Ada Lovelace",
          identities: [
            { identity_kind: "email", identity: "ada@example.com" },
            { identity_kind: "host", identity: OPS_HOST },
          ],
        },
      },
    ]);
  });
});

test("leaves an identity removed on the person form out of the saved person", async () => {
  const sentBodies: unknown[] = [];
  server.use(
    ADA_AND_OPS,
    getPutPersonMockHandler(async ({ request }) => {
      sentBodies.push(await request.json());
      return ADA;
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Change Ada" }));
  fireEvent.click(screen.getByRole("button", { name: "Host" }));
  fireEvent.change(screen.getByRole("textbox", { name: "Host" }), {
    target: { value: "laptop-07" },
  });
  fireEvent.click(screen.getByRole("button", { name: "Add identity" }));
  fireEvent.click(screen.getByRole("button", { name: "Remove ada@example.com" }));
  fireEvent.submit(screen.getByRole("textbox", { name: "Name" }));

  await waitFor(() => {
    expect(sentBodies).toEqual([
      { name: "Ada", identities: [{ identity_kind: "host", identity: "laptop-07" }] },
    ]);
  });
});

test("removes a person by their id", async () => {
  const removedPaths: string[] = [];
  server.use(
    ADA_AND_OPS,
    http.delete(`*${getDeletePersonUrl(":personId")}`, ({ request }) => {
      removedPaths.push(new URL(request.url).pathname);
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Remove Ops" }));

  await waitFor(() => {
    expect(removedPaths).toEqual([`/api/v0/people/${OPS.id}`]);
  });
});

test("sends one removal for a double click, so a second answer of not found raises no error", async () => {
  const response = heldResponse();
  let requests = 0;
  server.use(
    ADA_AND_OPS,
    http.delete(`*${getDeletePersonUrl(":personId")}`, async () => {
      requests += 1;
      if (requests > 1) return new HttpResponse(null, { status: 404 });
      await response.held;
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderSettings();

  const button = await screen.findByRole("button", { name: "Remove Ops" });
  fireEvent.click(button);
  fireEvent.click(button);
  response.release();

  await waitFor(() => {
    expect(screen.getByRole("button", { name: "Remove Ops" })).toHaveProperty("disabled", false);
  });
  expect(requests).toBe(1);
  expect(screen.queryByRole("alert")).toBeNull();
});

test("marks an account shared and unmarks one, sending the whole set each time", async () => {
  let accounts = ["acct-1"];
  const sentBodies: unknown[] = [];
  server.use(
    getListPeopleMockHandler({ items: [] }),
    getGetSharedAccountsMockHandler(() => ({ accounts })),
    getPutSharedAccountsMockHandler(async ({ request }) => {
      const body = await request.json();
      sentBodies.push(body);
      accounts = body.accounts;
      return body;
    }),
  );
  renderSettings();

  const account = await screen.findByRole("textbox", { name: "Shared account" });
  await screen.findByRole("button", { name: "Remove acct-1" });
  fireEvent.change(account, { target: { value: " acct-2 " } });
  fireEvent.submit(account);
  await waitFor(() => {
    expect(sentBodies).toEqual([{ accounts: ["acct-1", "acct-2"] }]);
  });
  const remove = await screen.findByRole("button", { name: "Remove acct-1" });
  await waitFor(() => {
    expect(remove.hasAttribute("disabled")).toBe(false);
  });
  fireEvent.click(remove);

  await waitFor(() => {
    expect(sentBodies).toEqual([{ accounts: ["acct-1", "acct-2"] }, { accounts: ["acct-2"] }]);
  });
  await waitFor(() => {
    expect(screen.queryByRole("button", { name: "Remove acct-1" })).toBeNull();
  });
  expect(account).toHaveProperty("value", "");
});

test("holds the shared accounts while a person's save runs, and while their read after it fails", async () => {
  const response = heldResponse();
  let isSharedDown = false;
  server.use(
    ADA_AND_OPS,
    http.get(`*${getGetSharedAccountsUrl()}`, () =>
      isSharedDown ? storeDown() : HttpResponse.json({ accounts: ["acct-1"] }),
    ),
    // The save can move acct-1 out of the set; the set's read after it fails.
    getPutPersonMockHandler(async () => {
      await response.held;
      isSharedDown = true;
      return ADA;
    }),
  );
  renderSettings();

  const account = await screen.findByRole("textbox", { name: "Shared account" });
  const heldControls = () =>
    [
      account,
      screen.getByRole("button", { name: "Add" }),
      screen.getByRole("button", { name: "Remove acct-1" }),
    ].map((control) => control.hasAttribute("disabled"));
  expect(heldControls()).toEqual([false, false, false]);
  fireEvent.click(await screen.findByRole("button", { name: "Change Ada" }));
  fireEvent.submit(screen.getByRole("textbox", { name: "Name" }));
  await waitFor(() => {
    expect(heldControls()).toEqual([true, true, true]);
  });
  response.release();

  // The failed refresh is a warning icon, which says what failed and how old the accounts shown are.
  await screen.findByRole("button", {
    name: /^Shared accounts didn't refresh\. These show data from /u,
  });
  expect(heldControls()).toEqual([true, true, true]);
});

test("holds the person form's fields while its save runs", async () => {
  const response = heldResponse();
  server.use(
    getListPeopleMockHandler({ items: [] }),
    getCreatePersonMockHandler(async () => {
      await response.held;
      return ADA;
    }),
  );
  renderSettings();

  // The form opens once the people have loaded.
  await screen.findByText("No people yet");
  fireEvent.click(screen.getByRole("button", { name: "Add person" }));
  const name = screen.getByRole("textbox", { name: "Name" });
  const identity = screen.getByRole("textbox", { name: "Email" });
  fireEvent.change(name, { target: { value: "Ada" } });
  fireEvent.change(identity, { target: { value: "ada@example.com" } });
  fireEvent.submit(name);

  await waitFor(() => {
    expect([name, identity].map((field) => field.hasAttribute("disabled"))).toEqual([true, true]);
  });
  response.release();
});

test("names why the shared accounts couldn't load, and loads them again on retry", async () => {
  let isDown = true;
  server.use(
    getListPeopleMockHandler({ items: [] }),
    http.get(`*${getGetSharedAccountsUrl()}`, () =>
      isDown ? storeDown() : HttpResponse.json({ accounts: ["acct-1"] }),
    ),
  );
  renderSettings();

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("Shared accounts didn't load.");
  // The raw problem waits behind the error's details button.
  fireEvent.click(within(alert).getByRole("button", { name: "Error details" }));
  expect(await screen.findByText(/store down/u)).toBeDefined();
  isDown = false;
  fireEvent.click(within(alert).getByRole("button", { name: "Retry" }));

  await screen.findByRole("button", { name: "Remove acct-1" });
});

test("keeps the people on screen when their refresh fails, with a retry", async () => {
  let isDown = false;
  server.use(
    http.get(`*${getListPeopleUrl()}`, () =>
      isDown ? storeDown() : HttpResponse.json({ items: [ADA, OPS] }),
    ),
    // The removal succeeds, and the list's refresh after it fails.
    http.delete(`*${getDeletePersonUrl("*")}`, () => {
      isDown = true;
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Remove Ops" }));

  fireEvent.click(
    await screen.findByRole("button", { name: /^People didn't refresh\. These show data from / }),
  );
  screen.getByRole("button", { name: "Retry" });
  screen.getByRole("button", { name: "Remove Ada" });
});

test("adds no person while the people couldn't load, since the form names who an identity moves from", async () => {
  server.use(http.get(`*${getListPeopleUrl()}`, () => storeDown()));
  renderSettings();

  const alert = await screen.findByRole("alert");
  expect(alert.textContent).toContain("Retry");
  expect(screen.getByRole("button", { name: "Add person" }).hasAttribute("disabled")).toBe(true);
});

test("says who holds an identity is unknown once the people fail to load again", async () => {
  let isDown = false;
  server.use(
    http.get(`*${getListPeopleUrl()}`, () =>
      isDown ? storeDown() : HttpResponse.json({ items: [ADA, OPS] }),
    ),
    // Ops's removal succeeds, and the list's refresh after it fails.
    http.delete(`*${getDeletePersonUrl(OPS.id)}`, () => {
      isDown = true;
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Change Ada" }));
  fireEvent.click(screen.getByRole("button", { name: "Host" }));
  const host = screen.getByRole("textbox", { name: "Host" });
  fireEvent.change(host, { target: { value: OPS_HOST } });
  fireEvent.keyDown(host, { key: "Enter" });
  const identities = screen.getByRole("list", { name: "Identities" });
  const identityLines = () =>
    within(identities)
      .getAllByRole("listitem")
      .map((item) => item.textContent);
  expect(identityLines()).toEqual(["Emailada@example.com", `Host${OPS_HOST}moves from Ops`]);
  fireEvent.click(screen.getByRole("button", { name: "Remove Ops" }));

  await screen.findByRole("button", { name: /^People didn't refresh\. These show data from / });
  // Each identity's holder is unknown, a warning icon beside it rather than words.
  expect(identityLines()).toEqual(["Emailada@example.com", `Host${OPS_HOST}`]);
  expect(
    within(identities).getAllByRole("button", {
      name: "People didn't load, so who this identity moves from is unknown.",
    }),
  ).toHaveLength(2);
});

test("names each removal that failed, one overtaken by another", async () => {
  const response = heldResponse();
  server.use(
    ADA_AND_OPS,
    // Ada's removal fails once Ops's has started; Ops's fails too.
    http.delete(`*${getDeletePersonUrl(ADA.id)}`, async () => {
      await response.held;
      return storeDown();
    }),
    http.delete(`*${getDeletePersonUrl(OPS.id)}`, () => {
      response.release();
      return storeDown();
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Remove Ada" }));
  fireEvent.click(screen.getByRole("button", { name: "Remove Ops" }));

  await screen.findByText("Couldn't remove Ada: Server error: store down");
  await screen.findByText("Couldn't remove Ops: Server error: store down");
});

test("says the API didn't answer a removal whose failure isn't a problem", async () => {
  server.use(
    ADA_AND_OPS,
    http.delete(`*${getDeletePersonUrl(ADA.id)}`, () => HttpResponse.error()),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Remove Ada" }));

  await screen.findByText("Couldn't remove Ada: the scry API didn't answer");
});

test("keeps a failed removal's error while another removal succeeds", async () => {
  let isHostRemoved = false;
  server.use(
    ADA_AND_OPS,
    http.delete(`*${getDeletePersonUrl(ADA.id)}`, () => storeDown()),
    http.delete(`*${getDeletePersonUrl(OPS.id)}`, () => {
      isHostRemoved = true;
      return new HttpResponse(null, { status: 204 });
    }),
  );
  renderSettings();

  fireEvent.click(await screen.findByRole("button", { name: "Remove Ada" }));
  const adaFailure = "Couldn't remove Ada: Server error: store down";
  await screen.findByText(adaFailure);
  fireEvent.click(screen.getByRole("button", { name: "Remove Ops" }));

  await waitFor(() => {
    expect(isHostRemoved).toBe(true);
  });
  expect(screen.getByText(adaFailure)).toBeDefined();
});
