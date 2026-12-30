import { afterEach, expect, test, vi } from "vite-plus/test";
import { DEV_NETWORK_KEY, DEV_NETWORK_SCRIPT } from "./dev-network";
import { writeStored } from "./stored";

afterEach(() => {
  localStorage.clear();
  vi.unstubAllGlobals();
});

test.each([
  { mode: "failing", status: 503 },
  { mode: "normal", status: 200 },
])(
  "the head script answers /api as the dev menu's $mode mode keeps it",
  async ({ mode, status }) => {
    vi.stubGlobal(
      "fetch",
      vi.fn<typeof fetch>(async () => new Response("{}", { status: 200 })),
    );
    writeStored(DEV_NETWORK_KEY, mode);

    // Runs the script as the page's <head> does; happy-dom doesn't run inline scripts itself.
    // oxlint-disable-next-line no-new-func, typescript/no-implied-eval -- the script is the module's own constant
    Reflect.apply(new Function(DEV_NETWORK_SCRIPT), undefined, []);

    expect((await globalThis.fetch("/api/v0/sessions")).status).toBe(status);
  },
);
