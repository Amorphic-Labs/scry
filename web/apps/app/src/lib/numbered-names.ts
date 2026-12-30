/** Number duplicate labels by stable raw ID so a refresh can reorder rows without swapping their names. */
export function numberedNames(
  items: ReadonlyArray<{ readonly id: string; readonly name: string }>,
): Map<string, string> {
  const groups = new Map<string, string[]>();
  for (const { id, name } of items) {
    const ids = groups.get(name) ?? [];
    ids.push(id);
    groups.set(name, ids);
  }
  const names = new Map<string, string>();
  for (const [name, ids] of groups) {
    if (ids.length < 2) continue;
    let number = 1;
    for (const id of ids.toSorted()) {
      // A custom label may already contain a number.
      while (groups.has(`#${number} · ${name}`)) number += 1;
      names.set(id, `#${number} · ${name}`);
      number += 1;
    }
  }
  return names;
}
