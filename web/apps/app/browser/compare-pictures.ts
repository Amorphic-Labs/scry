import { mkdir, readFile, writeFile } from "node:fs/promises";
import type { Page } from "@playwright/test";
import { z } from "zod";
import { namesPage } from "./page-changes";

/** The artifact holds every new picture and a side-by-side comparison for each change. */
export const PICTURES = "../../../.context/pictures";

// A long description can exceed the operating system's limit for a single environment variable.
async function description(): Promise<string> {
  const path = process.env["GITHUB_EVENT_PATH"];
  if (path === undefined) return "";
  const event = z.object({ pull_request: z.object({ body: z.string().nullable() }) });
  return event.parse(JSON.parse(await readFile(path, "utf8"))).pull_request.body ?? "";
}

/** Writes the comparison before failing so an undeclared change still has a picture. */
export async function comparePictures(page: Page, picture: string, after: Buffer): Promise<void> {
  const before = await readFile(`${PICTURES}/before/${picture}.png`);
  if (before.equals(after)) return;

  // Use Chromium's PNG decoder on a blank page. Pad unequal heights with transparency so
  // adding or removing a whole section counts even when the common rows are identical.
  await page.goto("about:blank");
  const comparison = await page.evaluate(
    async (images) => {
      const [left, right] = await Promise.all(
        images.map(async (source) => {
          const image = new Image();
          image.src = `data:image/png;base64,${source}`;
          await image.decode();
          return image;
        }),
      );
      if (!left || !right) throw new Error("expected two pictures");
      const width = Math.max(left.width, right.width);
      const height = Math.max(left.height, right.height);
      const canvas = document.createElement("canvas");
      canvas.width = width * 3;
      canvas.height = height;
      const context = canvas.getContext("2d");
      if (context === null) throw new Error("cannot draw the comparison");
      context.drawImage(left, 0, 0);
      context.drawImage(right, width, 0);
      const oldPixels = context.getImageData(0, 0, width, height);
      const diff = context.getImageData(width, 0, width, height);
      const old = new Uint32Array(oldPixels.data.buffer);
      const pixels = new Uint32Array(diff.data.buffer);
      let changed = left.width !== right.width || left.height !== right.height;
      for (const [index, pixel] of pixels.entries()) {
        if (pixel !== old[index]) {
          changed = true;
          diff.data.set([255, 0, 80, 255], index * 4);
        } else diff.data[index * 4 + 3] = 60;
      }
      if (!changed) return null;
      context.putImageData(diff, width * 2, 0);
      return canvas.toDataURL().slice("data:image/png;base64,".length);
    },
    [before.toString("base64"), after.toString("base64")],
  );
  if (comparison === null) return;
  await mkdir(`${PICTURES}/changed`, { recursive: true });
  await writeFile(`${PICTURES}/changed/${picture}.png`, Buffer.from(comparison, "base64"));
  const name = picture.slice(0, picture.indexOf("-"));
  if (!namesPage(await description(), name)) {
    throw new Error(
      `${picture} changed. Add "Pages: ${name}" on its own line in the pull request description. If you already have a Pages line, append ", ${name}" to it.`,
    );
  }
}
