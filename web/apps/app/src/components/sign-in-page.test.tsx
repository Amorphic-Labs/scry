import { getSignInUrl } from "@scry/api/endpoints/sign-in/sign-in";
import { SignInRequest } from "@scry/api/model";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { HttpResponse, http } from "msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, beforeEach, expect, test, vi } from "vite-plus/test";

const server = setupServer();
const reload = vi.fn();
let sent: SignInRequest[] = [];

beforeAll(() => {
  server.listen({ onUnhandledFrame: "error" });
});
beforeEach(() => {
  sent = [];
  vi.spyOn(location, "reload").mockImplementation(reload);
  server.use(
    http.post(`*${getSignInUrl()}`, async ({ request }) => {
      const body = SignInRequest.parse(await request.json());
      sent.push(body);
      if ("key" in body && body.key === "the-key") return new HttpResponse(null, { status: 204 });
      const problem = { type: "/problems/signed-out", title: "Signed out", status: 401 };
      return HttpResponse.json(problem, { status: 401 });
    }),
  );
});
afterEach(() => {
  cleanup();
  server.resetHandlers();
  vi.restoreAllMocks();
  vi.resetModules();
  reload.mockClear();
  history.replaceState(null, "", "/");
});
afterAll(() => {
  server.close();
});

/** Opens the page at `address`, as a browser loads it: the modules read the address once. */
async function open(address: string) {
  history.replaceState(null, "", address);
  const { SignInPage } = await import("./sign-in-page");
  render(
    <QueryClientProvider client={new QueryClient()}>
      <SignInPage />
    </QueryClientProvider>,
  );
}

test("an expired link leaves the address bar and says how to get a new one", async () => {
  await open("/sessions?range=7d#sign-in=1.expired");
  expect(`${location.pathname}${location.search}${location.hash}`).toBe("/sessions?range=7d");
  expect(await screen.findByText(/link has expired/u)).toBeDefined();
  expect(sent).toEqual([{ code: "1.expired" }]);
  expect(reload).not.toHaveBeenCalled();
});

test("a link opened in a tab that already shows the page loads it again", async () => {
  await open("/");
  location.hash = "#sign-in=1.code";
  await vi.waitFor(() => expect(reload).toHaveBeenCalled());
});

test("a wrong key is refused beside its field, and the right one loads the page again", async () => {
  await open("/");
  const field = screen.getByLabelText<HTMLInputElement>("Or enter the sign-in key");
  const submit = (key: string) => {
    fireEvent.change(field, { target: { value: key } });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
  };
  submit("wrong");
  expect((await screen.findByRole("alert")).textContent).toMatch(/isn't scry's sign-in key/u);
  expect(field.getAttribute("aria-invalid")).toBe("true");
  submit(" the-key ");
  await vi.waitFor(() => expect(reload).toHaveBeenCalledOnce());
  expect(sent).toEqual([{ key: "wrong" }, { key: "the-key" }]);
});
