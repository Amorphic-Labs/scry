//! A failure's message reduced to a template, for every harness's failure rows: the variable
//! parts of its first line replaced by placeholders, so failures that differ only in a path, an
//! id or a number share one template.

use std::sync::LazyLock;

use regex::{Captures, Regex};

/// The most of a line scanned, so a template costs bounded work.
const SCANNED_BYTES_MAX: usize = 4096;
/// The most characters a template keeps.
const TEMPLATE_CHARS_MAX: usize = 256;

/// Text quoted in `"…"` or `` `…` `` on one line.
static QUOTED: LazyLock<Regex> = LazyLock::new(|| pattern(r#""[^"\n]*"|`[^`\n]*`"#));
/// Text quoted in `'…'`, after a start, space, `(`, `=` or `:`, so an apostrophe stays.
static SINGLE_QUOTED: LazyLock<Regex> = LazyLock::new(|| pattern(r"(^|[\s(=:])'[^'\n]*'"));
/// [`QUOTED`] on a line cut at [`SCANNED_BYTES_MAX`], where a quote still open runs to the cut.
static QUOTED_TO_CUT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#""[^"\n]*(?:"|\z)|`[^`\n]*(?:`|\z)"#));
/// [`SINGLE_QUOTED`] on a line cut at [`SCANNED_BYTES_MAX`], where a quote still open runs to
/// the cut.
static SINGLE_QUOTED_TO_CUT: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(^|[\s(=:])'[^'\n]*(?:'|\z)"));
static URL: LazyLock<Regex> = LazyLock::new(|| pattern(r"[A-Za-z][A-Za-z0-9+.-]*://\S+"));
static EMAIL: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}"));
static UUID: LazyLock<Regex> = LazyLock::new(|| {
    pattern(r"\b[0-9A-Fa-f]{8}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{4}-[0-9A-Fa-f]{12}\b")
});
/// `0x…`, or a run of 7 or more hex digits; [`hex`] keeps a run without both a digit and a
/// letter, which is a word or a number.
static HEX: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"\b(?:0[xX][0-9A-Fa-f]+|[0-9A-Fa-f]{7,})\b"));
/// A prefixed id, such as `toolu_…`, `req_…` or `msg_…`.
static PREFIXED_ID: LazyLock<Regex> = LazyLock::new(|| pattern(r"\b[a-z]+_[A-Za-z0-9]{16,}\b"));
/// A token that holds a `/` or opens with a drive letter; a `:` after it stays.
static PATH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r#"(?:\b[A-Za-z]:\\|[^\s:,;()\[\]{}<>"'`]*/)[^\s:,;()\[\]{}<>"'`]*"#));
/// A number with an optional unit; [`number`] keeps one glued to a letter (`E0425`, `utf8`).
static NUMBER: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"-?\d+(?:\.\d+)?(?:ms|s|m|h|[KMG]?B|%)?"));

fn pattern(text: &str) -> Regex {
    Regex::new(text).expect("a template pattern compiles")
}

/// The template of a failure's message `text`; `None` when `text` has no non-blank line.
///
/// It is the first non-blank line with quoted text, URLs, emails, paths, UUIDs, hex, prefixed
/// ids and numbers replaced by `<str>`, `<url>`, `<email>`, `<path>`, `<uuid>`, `<hex>`, `<id>`
/// and `<num>`, its whitespace collapsed, and at most 256 characters.
pub fn message_template(text: &str) -> Option<Box<str>> {
    // Indentation is cut first, so it never takes the scanned budget.
    let line = text
        .lines()
        .map(str::trim_start)
        .find(|line| !line.is_empty())?;
    let scanned_end = line.floor_char_boundary(SCANNED_BYTES_MAX);
    let (quoted, single_quoted) = if scanned_end < line.len() {
        (&QUOTED_TO_CUT, &SINGLE_QUOTED_TO_CUT)
    } else {
        (&QUOTED, &SINGLE_QUOTED)
    };
    let line = &line[..scanned_end];

    // In this order: a later pattern would match inside an earlier one's text, and a path's
    // placeholder must take the ids in its file name before they become placeholders of their
    // own, which would split it.
    let line = quoted.replace_all(line, "<str>");
    let line = single_quoted.replace_all(&line, "$1<str>");
    let line = URL.replace_all(&line, "<url>");
    let line = EMAIL.replace_all(&line, "<email>");
    let line = PATH.replace_all(&line, "<path>");
    let line = UUID.replace_all(&line, "<uuid>");
    let line = HEX.replace_all(&line, hex);
    let line = PREFIXED_ID.replace_all(&line, "<id>");
    let line = NUMBER.replace_all(&line, |found: &Captures<'_>| number(&line, found));

    let collapsed = line.split_whitespace().collect::<Vec<_>>().join(" ");
    Some(collapsed.chars().take(TEMPLATE_CHARS_MAX).collect())
}

/// `<hex>` for `0x…` or a run with a digit and a letter; else the run as it was.
fn hex(found: &Captures<'_>) -> String {
    let run = &found[0];
    let is_hex = run.starts_with("0x")
        || run.starts_with("0X")
        || (run.contains(|c: char| c.is_ascii_digit())
            && run.contains(|c: char| c.is_ascii_alphabetic()));
    if is_hex { "<hex>".into() } else { run.into() }
}

/// `<num>` for a number in `line` that no letter, digit or `_` touches, a `-` glued to a word
/// before it staying as text (`2026-11-05`); else the number as it was.
fn number(line: &str, found: &Captures<'_>) -> String {
    let whole = found.get(0).expect("a match has its whole text");
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let before = line[..whole.start()].chars().next_back();
    let after = line[whole.end()..].chars().next();
    if after.is_some_and(is_word) {
        return whole.as_str().into();
    }
    match whole.as_str().strip_prefix('-') {
        Some(_) if before.is_some_and(is_word) => "-<num>".into(),
        _ if before.is_some_and(is_word) => whole.as_str().into(),
        _ => "<num>".into(),
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn variable_parts_become_placeholders() {
        let long = "x".repeat(201);
        let long_double = format!(r#"Unknown tool "{long}""#);
        let long_single = format!("Unknown tool '{long}'");
        let long_backtick = format!("Unknown tool `{long}`");
        let indented = format!("{}permission denied", " ".repeat(SCANNED_BYTES_MAX + 1));
        let cases = [
            (long_double.as_str(), "Unknown tool <str>"),
            (long_single.as_str(), "Unknown tool <str>"),
            (long_backtick.as_str(), "Unknown tool <str>"),
            (indented.as_str(), "permission denied"),
            ("cat: /tmp/3f2a9c1.txt: missing", "cat: <path>: missing"),
            (
                "read /var/log/5e55a0e1-0000-4000-8000-000000000001.jsonl failed",
                "read <path> failed",
            ),
            (
                "open ./toolu_0123456789abcdefgh/out failed",
                "open <path> failed",
            ),
            (r#"File "src/main.rs" not found"#, "File <str> not found"),
            ("File doesn't exist", "File doesn't exist"),
            ("Unknown tool 'foo_bar'", "Unknown tool <str>"),
            (
                "fetch https://example.com/a?b=1 failed: 404",
                "fetch <url> failed: <num>",
            ),
            (
                "cat: /tmp/a.txt: No such file or directory",
                "cat: <path>: No such file or directory",
            ),
            ("commit 3f2a9c1 not found", "commit <hex> not found"),
            (
                "request req_011CVabcdefghijklmnop failed",
                "request <id> failed",
            ),
            (
                "MCP error -32602: Invalid params",
                "MCP error <num>: Invalid params",
            ),
            ("timed out after 120000ms", "timed out after <num>"),
            (
                "error[E0425]: cannot find value",
                "error[E0425]: cannot find value",
            ),
            ("mail someone@example.com now", "mail <email> now"),
            (
                "session 5e55a0e1-0000-4000-8000-000000000001 ended",
                "session <uuid> ended",
            ),
            ("on 2026-11-05 at 0x1f", "on <num>-<num>-<num> at <hex>"),
            (
                "waited 1234567 ms for deadbeef",
                "waited <num> ms for deadbeef",
            ),
            ("  \n  first   line \nsecond", "first line"),
        ];
        for (text, template) in cases {
            assert_eq!(message_template(text).as_deref(), Some(template), "{text}");
        }
    }

    #[test]
    fn a_quote_open_at_the_cut_runs_to_the_cut() {
        let long = "x".repeat(SCANNED_BYTES_MAX + 1000);
        let long_double = format!(r#"Unknown tool "{long}""#);
        let long_single = format!("Unknown tool '{long}'");
        let long_backtick = format!("Unknown tool `{long}`");
        // A quote closed before the cut, and an apostrophe, stay as they were.
        let closed_before_the_cut = format!(r#"Unknown tool "x" {long}"#);
        let closed_kept = format!("Unknown tool <str> {long}");
        let apostrophe_before_the_cut = format!("File doesn't exist {long}");
        let cases = [
            (long_double.as_str(), "Unknown tool <str>"),
            (long_single.as_str(), "Unknown tool <str>"),
            (long_backtick.as_str(), "Unknown tool <str>"),
            // A line that fits keeps a quote with no close as text.
            (r#"expected '"' got EOF"#, "expected <str> got EOF"),
            (r#"Unknown tool "foo"#, r#"Unknown tool "foo"#),
        ];
        for (text, template) in cases {
            assert_eq!(message_template(text).as_deref(), Some(template), "{text}");
        }
        for (text, kept) in [
            (&closed_before_the_cut, &closed_kept),
            (&apostrophe_before_the_cut, &apostrophe_before_the_cut),
        ] {
            let template: String = kept.chars().take(TEMPLATE_CHARS_MAX).collect();
            assert_eq!(message_template(text).as_deref(), Some(&*template));
        }
    }

    #[test]
    fn text_with_no_line_has_no_template() {
        for text in ["", "\n  \n", " \t "] {
            assert_eq!(message_template(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_long_line_is_cut_at_a_char_boundary() {
        // `é` is 2 bytes, so the leading `a` puts the scan limit inside one.
        let template = message_template(&format!("a{}", "é".repeat(5000))).expect("a line");
        let cut = format!("a{}", "é".repeat(TEMPLATE_CHARS_MAX - 1));
        assert_eq!(&*template, cut);
    }

    proptest! {
        #[test]
        fn any_text_gives_a_short_single_line_template(text in any::<String>()) {
            if let Some(template) = message_template(&text) {
                prop_assert!(!template.is_empty());
                prop_assert!(template.chars().count() <= TEMPLATE_CHARS_MAX);
                prop_assert!(!template.contains('\n'));
            }
        }

        #[test]
        fn error_like_text_with_a_word_gives_a_template(
            text in "[a-zA-Z0-9 _:/.\"'`@()=-]{0,60}[a-zA-Z0-9_:/.\"'`@()=-][a-zA-Z0-9 _:/.\"'`@()=-]{0,60}",
        ) {
            let template = message_template(&text);
            prop_assert!(template.is_some_and(|template| !template.is_empty()), "{text:?}");
        }
    }
}
