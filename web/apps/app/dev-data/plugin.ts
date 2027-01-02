import type { IncomingMessage, ServerResponse } from "node:http";
import type { Plugin, ViteDevServer } from "vite-plus";
import { answer, initialEdits } from "./api.ts";
import type { Answer, Edits } from "./api.ts";
import { DATASET_COOKIE, DEFAULT_DATASET, parseDataset } from "./datasets.ts";
import type { Dataset, MockDataset } from "./datasets.ts";
import { buildWorld } from "./world.ts";
import type { World } from "./world.ts";

/** How long a world serves before it is built again at the new time, so running sessions stay current. */
const WORLD_TTL_MS = 5 * 60_000;

/**
 * In the dev server, answers `/api` from the data set the request's cookie or `?dataset=` names.
 * Requests for `live` go on to the proxy to the scry server, or fail with a problem when the dev
 * server has none. Writes change an in-memory copy of the data set, kept until the dev server
 * stops.
 */
export function devData({ hasLiveServer }: { hasLiveServer: boolean }) {
  const worlds = new Map<MockDataset, World>();
  const edits = new Map<MockDataset, Edits>();
  const stateOf = (dataset: MockDataset): { world: World; edits: Edits } => {
    const nowMs = Date.now();
    const cached = worlds.get(dataset);
    const world =
      cached !== undefined && nowMs - cached.nowMs < WORLD_TTL_MS
        ? cached
        : buildWorld(dataset, nowMs);
    worlds.set(dataset, world);
    const datasetEdits = edits.get(dataset) ?? initialEdits(world);
    edits.set(dataset, datasetEdits);
    return { world, edits: datasetEdits };
  };

  return {
    name: "scry-dev-data",
    apply: "serve",
    configureServer(server: Pick<ViteDevServer, "middlewares">) {
      // Added before Vite's own middlewares, so it runs ahead of the `/api` proxy.
      server.middlewares.use((request, response, next) => {
        const url = new URL(request.url ?? "/", "http://dev.invalid");
        const chosen = parseDataset(url.searchParams.get("dataset"));
        if (chosen !== undefined) {
          response.setHeader("set-cookie", `${DATASET_COOKIE}=${chosen}; Path=/; SameSite=Lax`);
        }
        if (!url.pathname.startsWith("/api/")) {
          next();
          return;
        }
        const dataset = chosen ?? cookieDataset(request) ?? DEFAULT_DATASET;
        if (dataset === "live") {
          if (hasLiveServer) {
            url.searchParams.delete("dataset");
            // oxlint-disable-next-line no-param-reassign -- the proxy forwards request.url, and the scry server refuses the dev-only parameter
            request.url = `${url.pathname}${url.search}`;
            next();
            return;
          }
          sendJson(response, 503, {
            type: "/problems/busy",
            title: "Busy",
            status: 503,
            detail: "the Live data set needs a scry server: start the dev server with `just dev`",
          });
          return;
        }
        if (url.pathname === "/api/v0/live") {
          sendTicks(response);
          return;
        }
        // A failed body read reaches Vite's error handler, which answers 500.
        respond(request, url, stateOf(dataset)).then(
          ({ status, body, file, delayMs }) =>
            setTimeout(() => {
              if (file === undefined) sendJson(response, status, body);
              else sendFile(response, file);
            }, delayMs),
          next,
        );
      });
    },
  } satisfies Plugin;
}

async function respond(
  request: IncomingMessage,
  url: URL,
  { world, edits }: { world: World; edits: Edits },
): Promise<Answer> {
  const body = await readJson(request);
  return answer(world, edits, request.method ?? "GET", url, body);
}

function cookieDataset(request: IncomingMessage): Dataset | undefined {
  const cookies = (request.headers.cookie ?? "")
    .split(";")
    .map((cookie) => cookie.trim().split("="));
  return parseDataset(cookies.find(([name]) => name === DATASET_COOKIE)?.[1]);
}

/** The request's JSON body, or null when it has none. */
async function readJson(request: IncomingMessage): Promise<unknown> {
  const chunks: Buffer[] = [];
  for await (const chunk of request) {
    chunks.push(Buffer.isBuffer(chunk) ? chunk : Buffer.from(String(chunk)));
  }
  const text = Buffer.concat(chunks).toString("utf8");
  return text === "" ? null : JSON.parse(text);
}

/** Sends an export as the server does: an attachment, which the browser saves. */
function sendFile(response: ServerResponse, file: NonNullable<Answer["file"]>) {
  const headers = {
    "content-type": file.contentType,
    "content-disposition": `attachment; filename="scry-export.${file.extension}"`,
  };
  response.writeHead(200, headers).end(file.text);
}

function sendJson(response: ServerResponse, status: number, body: unknown) {
  if (body === null) {
    response.writeHead(status).end();
    return;
  }
  const contentType = status >= 400 ? "application/problem+json" : "application/json";
  response.writeHead(status, { "content-type": contentType }).end(JSON.stringify(body));
}

/** Synthetic data never changes, but the live feed still sends its two-second heartbeat. */
function sendTicks(response: ServerResponse) {
  response.writeHead(200, { "content-type": "text/event-stream", "cache-control": "no-cache" });
  response.flushHeaders();
  const timer = setInterval(() => response.write('data: {"kind":"tick"}\n\n'), 2000);
  response.on("close", () => clearInterval(timer));
}
