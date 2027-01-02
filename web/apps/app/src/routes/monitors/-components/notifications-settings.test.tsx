import {
  getAddDestinationMockHandler,
  getDeleteNotificationsMockHandler,
  getGetNotificationsMockHandler,
  getPutNotificationsMockHandler,
  getTestNotificationsMockHandler,
} from "@scry/api/endpoints/notifications/notifications.msw";
import { getAddDestinationUrl } from "@scry/api/endpoints/notifications/notifications";
import type { NotificationSettings } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { guessedFormat } from "./notification-format";
import { NotificationsSettings } from "./notifications-settings";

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

const SAVED: NotificationSettings = {
  host: "ntfy.sh",
  format: "ntfy",
  destination_id: "00000000-0000-4000-8000-000000000001",
  name: "",
  alerts: "all",
  sends_waits: true,
  wait_seconds: 3,
  include_question: false,
  last_delivery: null,
};

/** Renders the section over an API that holds `settings` until a save, and keeps what it is sent. */
function renderSettings(
  settings: NotificationSettings | null,
  appUrl?: string,
  deliveryError?: string,
) {
  const sent: unknown[] = [];
  let stored = settings;
  server.use(
    getGetNotificationsMockHandler(() => ({
      ...(deliveryError === undefined ? {} : { delivery_error: deliveryError }),
      ...(appUrl === undefined ? {} : { app_url: appUrl }),
      destinations: stored === null ? [] : [stored],
    })),
    getAddDestinationMockHandler(async ({ request }) => {
      sent.push(await request.json());
      stored = SAVED;
      return { destinations: [stored] };
    }),
    getPutNotificationsMockHandler(async ({ request }) => {
      sent.push(await request.json());
      stored = SAVED;
      return { destinations: [stored] };
    }),
    getDeleteNotificationsMockHandler(() => {
      stored = null;
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  render(
    <QueryClientProvider client={client}>
      <NotificationsSettings />
    </QueryClientProvider>,
  );
  return sent;
}

const isPressed = (name: string) =>
  screen.getByRole("button", { name }).getAttribute("aria-pressed") === "true";

test("guesses the format from the address", () => {
  const guesses = {
    "https://ntfy.sh/topic": "ntfy",
    "http://ntfy.home.arpa:8080/topic": "ntfy",
    "https://hooks.slack.com/services/T0/B0/x": "slack",
    "https://discord.com/api/webhooks/1/x": "discord",
    "https://discord.com/api/webhooks/1/x/slack": "slack",
    "https://example.com/hook": "json",
    "https://exam": "json",
    "not an address": "ntfy",
  } as const;
  for (const [address, format] of Object.entries(guesses)) {
    expect(guessedFormat(address), address).toBe(format);
  }
});

test("saves a pasted address in the guessed format, then shows its host alone", async () => {
  const sent = renderSettings(null);
  fireEvent.click(await screen.findByRole("button", { name: "Add destination" }));
  const address = await screen.findByRole<HTMLInputElement>("textbox", { name: "Address" });
  fireEvent.change(address, { target: { value: " https://hooks.slack.com/services/secret " } });
  expect(isPressed("Slack")).toBe(true);
  fireEvent.click(screen.getByRole("switch", { name: "Waiting agents" }));
  // The user knows better than the guess.
  fireEvent.click(screen.getByRole("button", { name: "JSON" }));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));

  await screen.findAllByText("ntfy.sh");
  expect(document.body.textContent).not.toContain("secret");
  expect(sent).toEqual([
    {
      address: "https://hooks.slack.com/services/secret",
      format: "json",
      alerts: "all",
      name: "",
      sends_waits: false,
      wait_seconds: 3,
      include_question: false,
    },
  ]);
  expect(address.value).toBe("");
});

test("a change of what is sent keeps the saved address, and removing it ends the setting", async () => {
  const sent = renderSettings(SAVED);
  fireEvent.click(await screen.findByRole("button", { name: "Change ntfy" }));
  fireEvent.click(await screen.findByRole("button", { name: "None" }));
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => {
    expect(sent).toEqual([
      {
        address: null,
        format: "ntfy",
        name: "",
        alerts: "none",
        sends_waits: true,
        wait_seconds: 3,
        include_question: false,
      },
    ]);
  });

  await waitFor(() => {
    expect(screen.getByRole("button", { name: "Remove ntfy" }).hasAttribute("disabled")).toBe(
      false,
    );
  });
  fireEvent.click(screen.getByRole("button", { name: "Remove ntfy" }));
  await screen.findByText("Remove ntfy?");
  fireEvent.click(screen.getByRole("button", { name: "Remove" }));
  await screen.findByText("No destinations, so alerts show only in scry.");
  expect(screen.queryByRole("button", { name: "Remove" })).toBeNull();
});

test("a test says whether it arrived until the address changes", async () => {
  renderSettings(null);
  const failure = "It refused access (status 403). Check the address and any token in it.";
  server.use(
    getTestNotificationsMockHandler({ attempted_at: "2026-01-05T12:00:00Z", error: failure }),
  );
  fireEvent.click(await screen.findByRole("button", { name: "Add destination" }));
  const address = await screen.findByRole("textbox", { name: "Address" });
  fireEvent.change(address, { target: { value: "https://ntfy.sh/topic" } });
  fireEvent.click(screen.getByRole("button", { name: "Send a test" }));
  await waitFor(() => {
    expect(screen.getByRole("status").textContent).toContain(failure);
  });
  fireEvent.change(address, { target: { value: "https://ntfy.sh/other" } });
  expect(screen.getByRole("status").textContent).not.toContain(failure);
});

test("shows why the address was refused on its field", async () => {
  renderSettings(null);
  server.use(
    http.post(`*${getAddDestinationUrl()}`, () =>
      HttpResponse.json(
        {
          type: "/problems/validation",
          title: "Invalid body",
          status: 422,
          detail: null,
          errors: [{ field: "/address", message: "enter an address" }],
        },
        { status: 422, headers: { "content-type": "application/problem+json" } },
      ),
    ),
  );
  fireEvent.click(await screen.findByRole("button", { name: "Add destination" }));
  fireEvent.click(await screen.findByRole("button", { name: "Save" }));
  await screen.findByText("enter an address");
  const address = screen.getByRole("textbox", { name: "Address" });
  expect(address.getAttribute("aria-invalid")).toBe("true");
});

test("a question is opt-in for each destination and its delay is in seconds", async () => {
  const sent = renderSettings(SAVED);
  fireEvent.click(await screen.findByRole("button", { name: "Change ntfy" }));
  const field = await screen.findByRole<HTMLInputElement>("spinbutton", {
    name: "Wait in seconds",
  });
  expect(field.value).toBe("3");
  expect(screen.getByText(/^No link\./u)).toBeDefined();
  expect(screen.queryByText("Which branch should I use?")).toBeNull();
  fireEvent.click(screen.getByRole("switch", { name: "Include the question" }));
  await screen.findByText("Which branch should I use?");
  fireEvent.change(field, { target: { value: "12" } });
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => {
    expect(sent[0]).toMatchObject({ wait_seconds: 12, include_question: true });
  });
});

test("the preview shows the server address that opens on other devices", async () => {
  renderSettings(null, "https://scry.example.com");
  fireEvent.click(await screen.findByRole("button", { name: "Add destination" }));
  await screen.findByText("Links open scry at https://scry.example.com.");
});

test("replacing a destination requires a fresh choice to send question text", async () => {
  const sent = renderSettings({ ...SAVED, include_question: true });
  fireEvent.click(await screen.findByRole("button", { name: "Change ntfy" }));
  await screen.findByText("Which branch should I use?");
  fireEvent.change(screen.getByRole("textbox", { name: "Address" }), {
    target: { value: "https://example.com/another" },
  });
  expect(screen.queryByText("Which branch should I use?")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Save" }));
  await waitFor(() => expect(sent[0]).toMatchObject({ include_question: false }));
});

test("Settings explains how to restore delivery when curl is missing", async () => {
  const message = "scry couldn't find curl, so install curl on the machine running scry.";
  renderSettings(null, undefined, message);
  await screen.findByText(message);
});
