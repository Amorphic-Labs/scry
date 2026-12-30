/**
 * Marks the series `name` focused inside `root`, or clears the focus with null, outside React
 * render (web/DESIGN.md "Charts"): `root` carries `data-focusing` while a series is focused, and
 * each element with a matching `data-series` carries `data-focused`, so CSS dims the rest and a
 * legend hover re-renders nothing.
 */
export function focusSeries(root: HTMLElement | null, name: string | null): void {
  if (root === null) return;
  const { dataset } = root;
  if (name === null) delete dataset["focusing"];
  else dataset["focusing"] = "";
  for (const element of root.querySelectorAll<HTMLElement>("[data-series]")) {
    if (name !== null && element.dataset["series"] === name) element.dataset["focused"] = "";
    else delete element.dataset["focused"];
  }
}
