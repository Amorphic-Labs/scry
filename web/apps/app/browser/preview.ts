import type { FullConfig } from "@playwright/test";
import { preview } from "vite-plus";
import { devData } from "../dev-data/plugin.ts";

// oxlint-disable-next-line import/no-default-export -- Playwright loads a global setup from its default export
export default async function serveBuild(config: FullConfig) {
  const root = config.projects[0]?.name === "before" ? "../../../.context/base/web/apps/app" : ".";
  const api = devData({ hasLiveServer: false });
  const server = await preview({
    configFile: false,
    root,
    build: { outDir: "dist/client" },
    preview: { host: "127.0.0.1", port: 0 },
    plugins: [
      {
        name: "scry-browser",
        configurePreviewServer({ middlewares }) {
          api.configureServer({ middlewares });
          // The embedded server sends the same shell for every navigation.
          middlewares.use((request, _response, next) => {
            if (request.headers["sec-fetch-dest"] === "document") {
              // oxlint-disable-next-line no-param-reassign -- Vite serves the rewritten path
              request.url = "/_shell.html";
            }
            next();
          });
        },
      },
    ],
  });
  const url = server.resolvedUrls?.local[0];
  if (url === undefined) throw new Error("missing preview URL");
  process.env["PLAYWRIGHT_TEST_BASE_URL"] = url;
  return () => server.close();
}
