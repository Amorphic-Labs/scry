import { formatShare } from "#/components/charts/format";
import { harnessColors } from "#/components/charts/palette";
import { isHarness } from "#/lib/harness";

const HARNESS_COLORS = harnessColors((token) => `var(${token})`);

/** The CSS color a harness wears. */
export function harnessColor(harness: string | null): string {
  return harness !== null && isHarness(harness) ? HARNESS_COLORS[harness] : "var(--neutral-3)";
}

/** A change from `before` to `after` as a signed share, such as "+12%" or "−4.1%"; null with no base. */
export function changeShare(before: number, after: number): string | null {
  if (before === 0) return null;
  const change = (after - before) / before;
  if (Math.abs(change) < 0.005) return "flat";
  const text = formatShare(Math.abs(change));
  return change >= 0 ? `+${text}` : `−${text}`;
}
