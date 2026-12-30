import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { getRevealSecretsMockHandler } from "@scry/api/endpoints/sessions/sessions.msw";
import { setupServer } from "msw/node";
import { afterAll, afterEach, beforeAll, expect, test } from "vite-plus/test";
import { SecretText } from "./secret-text";

const server = setupServer();
beforeAll(() => server.listen({ onUnhandledFrame: "error" }));
afterEach(() => {
  cleanup();
  server.resetHandlers();
});
afterAll(() => server.close());

test("a revealed text secret remasks when its row's revision changes", async () => {
  const requests: URL[] = [];
  server.use(
    getRevealSecretsMockHandler(({ request }) => {
      requests.push(new URL(request.url));
      return { secrets: ["synthetic-old-row-secret"] };
    }),
  );
  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const text = (contentHash: string) => (
    <QueryClientProvider client={client}>
      <SecretText
        text="key [secret:test-rule:0]"
        source={{
          sessionId: "synthetic-session",
          source: "message",
          id: "synthetic-message",
          revision: { normalizer_version: 3, content_hash: contentHash },
        }}
      />
    </QueryClientProvider>
  );
  const view = render(text("1"));
  fireEvent.click(screen.getByRole("button", { name: "Reveal the test-rule secret" }));
  await screen.findByText("synthetic-old-row-secret");
  // A refetch shows the message's rewritten row, whose placeholder names another secret.
  view.rerender(text("2"));
  expect(screen.queryByText("synthetic-old-row-secret")).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Reveal the test-rule secret" }));
  await waitFor(() => expect(requests).toHaveLength(2));
  expect(requests.map((url) => url.searchParams.get("content_hash"))).toEqual(["1", "2"]);
});
