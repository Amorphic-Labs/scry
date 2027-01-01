//! Reading a JSON line that holds what JSON refuses, so that its other fields still count.

use std::borrow::Cow;

/// `line`, a JSON line as its harness wrote it, as text a JSON parser reads.
///
/// A byte that isn't UTF-8 becomes `?`, a control character a space, and the escape of half a
/// UTF-16 pair, which JavaScript writes for half an emoji, the escape of U+FFFD. Each takes as many
/// bytes as what it replaces, so an offset into the line, such as a secret's tag, still names the
/// same text. A line that holds none of them is returned as it is.
pub fn repaired_line(line: &[u8]) -> Cow<'_, str> {
    let text = readable_bytes(line);
    match lone_surrogates(&text).as_slice() {
        [] => text,
        escapes => {
            let mut repaired = String::with_capacity(text.len());
            let mut end = 0;
            for &start in escapes {
                repaired.push_str(&text[end..start]);
                repaired.push_str(r"\ufffd");
                end = start + ESCAPE_LENGTH;
            }
            repaired.push_str(&text[end..]);
            repaired.into()
        }
    }
}

/// The length of a `\uXXXX` escape.
const ESCAPE_LENGTH: usize = 6;

/// `line` with a `?` for each byte that isn't UTF-8 and a space for each control character below it,
/// which JSON takes outside a string only, where a space means the same.
fn readable_bytes(line: &[u8]) -> Cow<'_, str> {
    if let Ok(text) = str::from_utf8(line)
        && line.iter().all(|&byte| byte >= b' ')
    {
        return text.into();
    }
    let mut repaired = String::with_capacity(line.len());
    for chunk in line.utf8_chunks() {
        repaired.extend(chunk.valid().chars().map(|c| c.max(' ')));
        repaired.extend(chunk.invalid().iter().map(|_| '?'));
    }
    repaired.into()
}

/// Where each `\uXXXX` escape of a UTF-16 surrogate without its other half starts in `text`.
fn lone_surrogates(text: &str) -> Vec<usize> {
    let mut lone = Vec::new();
    // Every surrogate's first digit is a `d`, which few lines escape at all.
    if !text.contains(r"\ud") && !text.contains(r"\uD") {
        return lone;
    }
    let escape_at = |start: usize| {
        let digits = text
            .get(start..start + ESCAPE_LENGTH)?
            .strip_prefix(r"\u")?;
        u16::from_str_radix(digits, 16).ok()
    };
    let mut at = 0;
    while let Some(found) = text[at..].find('\\') {
        let start = at + found;
        at = match escape_at(start) {
            Some(0xD800..0xDC00)
                if matches!(escape_at(start + ESCAPE_LENGTH), Some(0xDC00..0xE000)) =>
            {
                start + 2 * ESCAPE_LENGTH
            }
            Some(0xD800..0xE000) => {
                lone.push(start);
                start + ESCAPE_LENGTH
            }
            // Any other escape: its second character is ASCII, unless the text isn't JSON.
            _ => text[start + 1..]
                .chars()
                .next()
                .map_or(text.len(), |escaped| start + 1 + escaped.len_utf8()),
        };
    }
    lone
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::repaired_line;

    /// The `text` field of `line` once repaired.
    fn text_of(line: &[u8]) -> Option<String> {
        let line: serde_json::Value = serde_json::from_str(&repaired_line(line)).ok()?;
        line["text"].as_str().map(str::to_owned)
    }

    #[test]
    fn half_an_emoji_becomes_a_replacement_character_and_a_whole_one_stays() {
        for (json, text) in [
            (r#"{"text":"a\ud83d"}"#, "a\u{fffd}"),
            (r#"{"text":"\uDE00b"}"#, "\u{fffd}b"),
            (r#"{"text":"\ud83d\ud83d\ude00"}"#, "\u{fffd}\u{1f600}"),
            (r#"{"text":"\ud83dude00"}"#, "\u{fffd}ude00"),
            (r#"{"text":"\uD83D\uDE00"}"#, "\u{1f600}"),
            // The backslash is escaped, so the text only spells an escape.
            (r#"{"text":"\\ud83d"}"#, r"\ud83d"),
            (r#"{"text":"\\\ud83d"}"#, "\\\u{fffd}"),
        ] {
            assert_eq!(text_of(json.as_bytes()).as_deref(), Some(text), "{json}");
        }
    }

    #[test]
    fn a_bad_byte_and_a_control_character_leave_the_line_readable() {
        assert_eq!(
            text_of(b"{\"text\":\"a\xff\xfeb\0c\"}").as_deref(),
            Some("a??b c")
        );
        // A block a power loss left empty, before the line.
        assert_eq!(text_of(b"\0\0\0{\"text\":\"d\"}").as_deref(), Some("d"));
    }

    proptest! {
        // A secret's tag names a byte range of the line, which must hold the same text after.
        #[test]
        fn a_repaired_line_keeps_every_readable_byte_in_its_place(line in any::<Vec<u8>>()) {
            let repaired = repaired_line(&line);
            prop_assert_eq!(repaired.len(), line.len());
            for (at, (before, after)) in line.iter().zip(repaired.bytes()).enumerate() {
                prop_assert!(*before == after || after == b'?' || after == b' ', "byte {}", at);
            }
        }

        // `\\PC` is any printable character; the halves and backslashes are what trips a parser.
        #[test]
        fn any_json_text_with_half_emojis_parses(
            parts in prop::collection::vec(
                prop_oneof![r#"[^"\\\x00-\x1f]{0,4}"#, r"\\u[dD][89a-fA-F][0-9a-f]{2}", r"\\\\", r"\\n"],
                0..12,
            )
        ) {
            let line = format!(r#"{{"text":"{}"}}"#, parts.concat());
            prop_assert!(text_of(line.as_bytes()).is_some(), "{}", line);
        }
    }
}
