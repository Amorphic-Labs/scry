import { writeFile } from "node:fs/promises";
import babel from "@rolldown/plugin-babel";
import tailwindcss from "@tailwindcss/vite";
import { tanstackStart } from "@tanstack/react-start/plugin/vite";
import viteReact, { reactCompilerPreset } from "@vitejs/plugin-react";
import type { Plugin } from "vite-plus";
import { defineConfig, lazyPlugins } from "vite-plus";
import { devData } from "./dev-data/plugin.ts";

const USE_JUST_DEV =
  "start the dev server with `just dev`, which points /api at this worktree's scry server";

// The scry server `just dev` passes in `SCRY_SERVER_URL`; without it only the synthetic data sets serve.
const liveServerUrl = process.env["SCRY_SERVER_URL"] ?? "";

/**
 * In the dev server, sends the Live data set's `/api` requests to this worktree's scry server, whose
 * http(s) URL and sign-in key `just dev` passes in `SCRY_SERVER_URL` and `SCRY_SIGN_IN_KEY`. Builds, previews and tests are unchanged: an
 * install's server serves the built app itself.
 */
function scryApi(): Plugin {
  return {
    name: "scry-api",
    config(_, { command, isPreview, mode }) {
      if (command !== "serve" || isPreview === true || mode === "test") {
        return {};
      }
      // `portless run --tailscale` serves the app on a tailnet host that Vite's host check would block.
      const tailnet = process.env["PORTLESS_TAILSCALE_URL"];
      return {
        server: {
          proxy:
            liveServerUrl === ""
              ? {}
              : {
                  "/api": {
                    target: serverOrigin(liveServerUrl),
                    headers: { Authorization: `Bearer ${process.env["SCRY_SIGN_IN_KEY"] ?? ""}` },
                  },
                },
          allowedHosts: tailnet === undefined ? [] : [new URL(tailnet).hostname],
        },
      };
    },
  };
}

/** The origin of `raw`, which must be an http(s) URL. */
function serverOrigin(raw: string): string {
  const notAUrl = `SCRY_SERVER_URL ${JSON.stringify(raw)} is not an http(s) URL: ${USE_JUST_DEV}`;
  let target: URL;
  try {
    target = new URL(raw);
  } catch (cause) {
    throw new Error(notAUrl, { cause });
  }
  if (target.protocol !== "http:" && target.protocol !== "https:") {
    throw new Error(notAUrl);
  }
  return target.origin;
}

// SPA mode: the build emits a static shell that the Rust server embeds; no JS server runs.
export default defineConfig({
  resolve: { tsconfigPaths: true },
  // The licence of each package the bundle took code from: a release ships them
  // (deploy/third-party-licenses.sh), and the app serves the file beside its own.
  build: { license: { fileName: "licenses.json" } },
  plugins: lazyPlugins(() => [
    tanstackStart({
      spa: {
        enabled: true,
        prerender: {
          // The router notes in the shell when its data was loaded, as `u:<milliseconds>`. Without
          // the time, two builds of one commit give the same file.
          onSuccess: ({ html }) =>
            writeFile(
              new URL("dist/client/_shell.html", import.meta.url),
              html.replaceAll(/\bu:\d{13}\b/gu, "u:0"),
            ),
        },
      },
    }),
    viteReact(),
    babel({ presets: [reactCompilerPreset()] }),
    tailwindcss(),
    scryApi(),
    devData({ hasLiveServer: liveServerUrl !== "" }),
  ]),
});
