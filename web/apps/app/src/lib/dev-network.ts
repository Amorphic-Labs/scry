/** Development only: where the dev menu's Network switch keeps its mode, as lib/stored writes it. */
export const DEV_NETWORK_KEY = "scry.dev-network";

/**
 * Development only: applies the dev menu's Network switch (`DEV_NETWORK_KEY`) before the first
 * request, so each page's loading, slow, error and partial states can be seen. Loading never
 * answers `/api`, Slow answers 4 s late, Failing answers every read with the server's busy problem
 * (retried, then shown), Partial fails a fixed quarter of the endpoints and slows another.
 */
export const DEV_NETWORK_SCRIPT = `(() => {
  try {
    const mode = JSON.parse(localStorage.getItem(${JSON.stringify(DEV_NETWORK_KEY)}));
    if (mode === null || mode === "normal") return;
    const real = window.fetch.bind(window);
    const wait = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
    const busy = () => new Response(JSON.stringify({ type: "/problems/busy", title: "Busy", status: 503, retry_after: 1, detail: "ClickHouse refused the read for load: try again shortly" }), { status: 503, headers: { "content-type": "application/problem+json" } });
    const bucket = (path) => { let h = 0; for (const c of path) h = (h * 31 + c.charCodeAt(0)) | 0; return Math.abs(h) % 4; };
    window.fetch = async (input, init) => {
      const path = new URL(typeof input === "string" ? input : input.url, location.href).pathname;
      if (!path.startsWith("/api/")) return real(input, init);
      if (mode === "loading") return new Promise(() => {});
      if (mode === "failing") return busy();
      if (mode === "slow") await wait(4000);
      if (mode === "partial" && bucket(path) === 0) return busy();
      if (mode === "partial" && bucket(path) === 1) await wait(6000);
      return real(input, init);
    };
  } catch {}
})()`;
