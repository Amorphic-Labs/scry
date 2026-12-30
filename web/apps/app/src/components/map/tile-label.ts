// Geist at 12px averages about 6.7px a character; a label keeps 7px of room each side.
const CHAR_PX = 6.7;
const PAD_PX = 14;
const LINE_PX = 16;

/** Whether `text` fits on one line in a tile `width` pixels wide, at 12px. */
export function fitsText(text: string, width: number): boolean {
  return text.length * CHAR_PX + PAD_PX <= width;
}

/** `text` broken at spaces into lines that fit `width`, or null when a word alone is too long. */
function wrap(text: string, width: number): string[] | null {
  const lines: string[] = [];
  let line = "";
  for (const word of text.split(" ")) {
    const next = line === "" ? word : `${line} ${word}`;
    if (fitsText(next, width)) line = next;
    else {
      if (line === "" || !fitsText(word, width)) return null;
      lines.push(line);
      line = word;
    }
  }
  if (line !== "") lines.push(line);
  return lines;
}

/**
 * What a tile prints: its whole name, wrapped at spaces over as many lines as the tile holds, with
 * its amount under it; else its amount alone; else nothing. A name never prints without its amount,
 * and no tile shows a cut fragment of a name. A tile that prints less than its name carries
 * `isPartial`, and its tooltip names it.
 */
export function tileText(
  name: string,
  amount: string,
  width: number,
  height: number,
): { name: readonly string[] | null; amount: string | null; isPartial: boolean } {
  const nameLines = Math.floor((height - 8 - LINE_PX) / LINE_PX);
  const lines = nameLines >= 1 && fitsText(amount, width) ? wrap(name, width) : null;
  if (lines !== null && lines.length <= nameLines) return { name: lines, amount, isPartial: false };
  // A wide, short tile, such as an icicle row, sets name and amount on one line.
  if (height >= 18 && fitsText(`${name} · ${amount}`, width)) {
    return { name: [`${name} · ${amount}`], amount: null, isPartial: false };
  }
  if (height >= 18 && fitsText(amount, width)) return { name: null, amount, isPartial: true };
  return { name: null, amount: null, isPartial: true };
}

/**
 * A group header's name: whole when it fits, else cut to at least 8 characters (a path from its
 * start, so its last segment shows), else none, so a header never shows a one- or two-letter stub.
 */
export function headerText(name: string, width: number): string | null {
  if (fitsText(name, width)) return name;
  const chars = Math.floor((width - PAD_PX) / CHAR_PX);
  if (chars < 9) return null;
  // A path keeps its end, the part that tells folders apart ("…cli/src").
  return name.includes("/") ? `…${name.slice(-(chars - 1))}` : `${name.slice(0, chars - 1)}…`;
}

/** Money as a map prints it, one way at every size: $8.77, $412, $9.9K, $1.2M. */
export function formatMapMoney(dollars: number): string {
  if (dollars >= 1e6) return `$${(dollars / 1e6).toFixed(1)}M`;
  if (dollars >= 1e3) return `$${(dollars / 1e3).toFixed(1)}K`;
  if (dollars >= 100) return `$${dollars.toFixed(0)}`;
  return `$${dollars.toFixed(2)}`;
}
