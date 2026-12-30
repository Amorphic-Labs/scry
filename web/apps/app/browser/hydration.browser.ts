import { expect, test } from "@playwright/test";
import { isDevHydration } from "./faults";
import { load } from "./pages";

// The dev server renders a route's HTML and the browser hydrates it, which the shipped build never
// does, so a mismatch there is no fault. React reports one in text as an uncaught error, which no
// console check sees, and one in attributes alone as a console error.
for (const part of ["text", "href"] as const) {
  test(`a hydration mismatch in ${part} on the dev server is no console error`, async ({
    page,
  }) => {
    // The server's skip link changes as it is parsed, before the app hydrates it.
    await page.addInitScript((changed) => {
      new MutationObserver((_, observer) => {
        const link = [...document.querySelectorAll("a")].find(
          (anchor) => anchor.textContent === "Skip to content",
        );
        if (link === undefined) return;
        if (changed === "text") link.textContent = "Skip to the page";
        else link.setAttribute("href", "#elsewhere");
        observer.disconnect();
      }).observe(document, { childList: true, subtree: true });
    }, part);
    const reported: string[] = [];
    page.on("pageerror", (error) => reported.push(error.message));
    page.on("console", (message) => {
      if (message.type() === "error") reported.push(message.text());
    });
    const faults = await load(page, "/usage", "typical");
    expect(reported.filter((message) => isDevHydration(message))).not.toEqual([]);
    expect(faults.consoleErrors.filter((message) => isDevHydration(message))).toEqual([]);
  });
}
