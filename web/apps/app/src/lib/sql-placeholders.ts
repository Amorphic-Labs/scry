// The placeholders of ClickHouse SQL, read as the server reads them (`placeholders` in
// `crates/server/src/monitors.rs`), for the parameter rows of a SQL monitor and the editor's marks.

/** A typed placeholder of SQL, such as `{repeats:UInt32}`. */
export interface Placeholder {
  readonly name: string;
  readonly type: string;
  /** Where its `{` is in the SQL, as an offset of the text. */
  readonly from: number;
  /** Where the text after its `}` starts. */
  readonly to: number;
}

const IDENTIFIER = /^[A-Za-z_][A-Za-z0-9_]*$/u;
const HEREDOC_TAG = /^[A-Za-z0-9_]*$/u;

/**
 * Where the text after a quoted string or identifier starts, `at` being the first character
 * after the opening `quote`: it ends at a lone `quote`, since a backslash escapes the next
 * character and a doubled quote is one.
 */
function afterQuoted(sql: string, at: number, quote: string): number {
  let position = at;
  while (position < sql.length) {
    const character = sql[position];
    if (character === "\\") {
      // Past the escaped character, whatever its width.
      const escaped = sql.codePointAt(position + 1);
      position += escaped === undefined ? 1 : 1 + (escaped > 0xffff ? 2 : 1);
    } else if (character === quote) {
      if (sql[position + 1] !== quote) return position + 1;
      position += 2;
    } else {
      position += 1;
    }
  }
  return sql.length;
}

/** Where the text after the comment that runs to the end of the line starting at `at` starts. */
function afterLine(sql: string, at: number): number {
  const end = sql.indexOf("\n", at);
  return end === -1 ? sql.length : end + 1;
}

/** Where the text after the block comment whose text starts at `at` starts; block comments nest. */
function afterBlockComment(sql: string, at: number): number {
  let depth = 1;
  let position = at;
  for (;;) {
    const slash = sql.indexOf("/", position);
    const star = sql.indexOf("*", position);
    const marker = slash === -1 || (star !== -1 && star < slash) ? star : slash;
    if (marker === -1) return sql.length;
    if (sql.startsWith("/*", marker)) {
      depth += 1;
      position = marker + 2;
    } else if (sql.startsWith("*/", marker)) {
      depth -= 1;
      position = marker + 2;
      if (depth === 0) return position;
    } else {
      position = marker + 1;
    }
  }
}

/** Where the text after the heredoc `$tag$...$tag$` whose opening `$` comes just before `at` starts, or `at` when it opens none. */
function afterHeredoc(sql: string, at: number): number {
  const close = sql.indexOf("$", at);
  if (close === -1) return at;
  const tag = sql.slice(at, close);
  if (!HEREDOC_TAG.test(tag)) return at;
  const delimiter = `$${tag}$`;
  const end = sql.indexOf(delimiter, close + 1);
  return end === -1 ? sql.length : end + delimiter.length;
}

/**
 * The typed placeholders of `sql`, as the server reads them (`placeholders` in
 * `crates/server/src/monitors.rs`, whose cases the two share): each `{name:Type}` whose name is an
 * identifier, outside the quoted strings and identifiers, heredocs and comments in which
 * ClickHouse substitutes none. A name used twice is listed twice. The SQL editor marks the same
 * placeholders the parameter rows follow.
 */
export function placeholdersOf(sql: string): Placeholder[] {
  const found: Placeholder[] = [];
  let at = 0;
  while (at < sql.length) {
    const character = sql.charAt(at);
    at += 1;
    switch (character) {
      case "{": {
        const close = sql.indexOf("}", at);
        if (close === -1) return found;
        const inner = sql.slice(at, close);
        const colon = inner.indexOf(":");
        if (colon !== -1) {
          const name = inner.slice(0, colon).trim();
          if (IDENTIFIER.test(name)) {
            found.push({ name, type: inner.slice(colon + 1).trim(), from: at - 1, to: close + 1 });
          }
        }
        at = close + 1;
        break;
      }
      case "'":
      case '"':
      case "`":
        at = afterQuoted(sql, at, character);
        break;
      case "#":
        at = afterLine(sql, at);
        break;
      case "-":
        if (sql[at] === "-") at = afterLine(sql, at);
        break;
      case "/":
        if (sql[at] === "*") at = afterBlockComment(sql, at + 1);
        break;
      case "$":
        at = afterHeredoc(sql, at);
        break;
      default:
        break;
    }
  }
  return found;
}
