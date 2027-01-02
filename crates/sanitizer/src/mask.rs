//! Masking tagged secrets in content rows at normalize time: each copy of a value a record's tags
//! name becomes a `[secret:<rule>:<index>]` placeholder, and the row keeps the masked text by index
//! for the reveal.

use std::cell::LazyCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::ops::{Bound, Range};

use aho_corasick::{AhoCorasick, AhoCorasickKind, Anchored, Input, MatchKind, StartKind};
use scry_schema::{ContentMut, SECRET_PREFIX};

use crate::{SecretMatch, SecretTag, TaggedField};

/// How many times a tagged value is read as JSON string text: a value tagged in a JSON line can
/// sit in a column decoded once, or twice when the line holds JSON text in a string, as a tool
/// call's arguments do.
const DECODINGS_MAX: usize = 2;

/// The length of the pieces a secret is cut into. A copy that a normalizer cut or rewrote (a value
/// cut at an extra field's 64 KiB, a token's digits replaced in an error's template) keeps its
/// other pieces masked.
const PIECE_BYTES: usize = 8;

/// The shortest run of pieces that masks without a whole copy in it: a shorter one is too likely
/// to be a word a tagged value shares with ordinary text, as `thinking` in a tagged flag name.
const PIECE_RUN_BYTES_MIN: usize = 16;

/// The text a `scry.secret.*` tag names, with the rule that tagged it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaggedText<'a> {
    /// The tag's rule, such as `github-pat`.
    pub rule: Box<str>,
    /// The bytes its range covers in the field it names.
    pub text: &'a str,
}

impl<'a> TaggedText<'a> {
    /// The text each tag in a log record's `attributes` names: a range of the attribute it names,
    /// or of `body`, the log's body, for a tag of the body. A tag spelled as no tag, or whose field
    /// is missing or whose range isn't on the field's character boundaries, names none.
    pub fn in_log(
        attributes: &'a BTreeMap<String, String>,
        body: &'a str,
    ) -> impl Iterator<Item = Self> {
        Self::named_by(attributes, Some(body))
    }

    /// The text each tag in a span's, span event's or resource's `attributes` names, as
    /// [`Self::in_log`] reads it, where no tag names a body.
    pub fn in_attributes(attributes: &'a BTreeMap<String, String>) -> impl Iterator<Item = Self> {
        Self::named_by(attributes, None)
    }

    fn named_by(
        attributes: &'a BTreeMap<String, String>,
        body: Option<&'a str>,
    ) -> impl Iterator<Item = Self> {
        attributes
            .range::<str, _>((Bound::Included(SECRET_PREFIX), Bound::Unbounded))
            .take_while(|(key, _)| key.starts_with(SECRET_PREFIX))
            .filter_map(|(_, tag)| SecretMatch::from_attribute(tag))
            .flat_map(move |tag| {
                let SecretTag {
                    secret_match: SecretMatch { rule, span },
                    field,
                } = tag;
                // A tag of an attribute keyed `Body` reads as a body tag, so it is read in both.
                let in_body = match field {
                    TaggedField::Body => body,
                    TaggedField::Attribute(_) => None,
                };
                let attribute = attributes.get(field.as_str()).map(String::as_str);
                [attribute, in_body]
                    .into_iter()
                    .flatten()
                    .filter_map(move |text| text.get(span.clone()))
                    .map(move |text| Self {
                        rule: rule.clone(),
                        text,
                    })
            })
    }
}

/// The secrets one record's tags name, to mask in each content row made from the record.
#[derive(Debug)]
pub struct RecordSecrets {
    /// Each tag's rule, which the pieces index.
    rules: Box<[Box<str>]>,
    /// The rule of each spelling a tagged value may take in a column, by its pattern in `copies`.
    spellings: Box<[usize]>,
    /// Finds the longest spelling that starts at a place.
    copies: AhoCorasick,
    /// Every piece of [`PIECE_BYTES`] bytes of each spelling, by the rule that tagged it.
    pieces: HashMap<[u8; PIECE_BYTES], usize>,
    /// Whether a spelling is shorter than a piece, so a copy may start where no piece does.
    has_spelling_under_piece: bool,
}

impl RecordSecrets {
    /// The secrets of `tagged`; `None` when there are none.
    pub fn new<'a>(tagged: impl IntoIterator<Item = TaggedText<'a>>) -> Option<Self> {
        let mut rules: Vec<Box<str>> = Vec::new();
        let mut pieces = HashMap::new();
        let mut seen = HashSet::new();
        let mut rule_by_spelling: HashMap<String, usize> = HashMap::new();
        for TaggedText { rule, text } in tagged {
            let rule = rules
                .iter()
                .position(|known| *known == rule)
                .unwrap_or_else(|| {
                    rules.push(rule);
                    rules.len() - 1
                });
            // One search finds every copy, even when the record tags the value many times.
            if !seen.insert((rule, text)) {
                continue;
            }
            for spelling in spellings_of(text) {
                for piece in spelling.as_bytes().array_windows::<PIECE_BYTES>() {
                    pieces.entry(*piece).or_insert(rule);
                }
                rule_by_spelling
                    .entry(spelling)
                    .and_modify(|known| *known = rule.min(*known))
                    .or_insert(rule);
            }
        }
        if rules.is_empty() {
            return None;
        }
        let (patterns, spellings): (Vec<String>, Vec<usize>) = rule_by_spelling.into_iter().unzip();
        Some(Self {
            rules: rules.into(),
            spellings: spellings.into(),
            has_spelling_under_piece: patterns.iter().any(|text| text.len() < PIECE_BYTES),
            copies: AhoCorasick::builder()
                .match_kind(MatchKind::LeftmostLongest)
                .start_kind(StartKind::Anchored)
                // The automatic choice is a DFA for few patterns, whose memory a long key multiplies
                // by the alphabet.
                .kind(Some(AhoCorasickKind::ContiguousNFA))
                .build(&patterns)
                .expect("a record's 8 MiB hold far fewer states than an automaton can"),
            pieces,
        })
    }

    /// Masks every run of `content`'s texts that holds a whole copy of a secret, or is made of
    /// pieces of one and at least 16 bytes long, and adds each run to its secrets,
    /// at the index its placeholder names, as the run reads once its text is read: a run of a text
    /// that is JSON reads as JSON string text decoded, so a secret one text holds escaped and
    /// another plain is one secret. Overlapping runs mask as one, under the rule of the leftmost.
    /// At the same start, the longest run wins. Equal spans use the rule seen first in the record.
    /// A run never starts or ends inside a backslash escape, so a JSON text stays valid.
    pub fn mask(&self, content: ContentMut<'_>) {
        let ContentMut { texts, secrets } = content;
        let mut masked: Vec<Box<str>> = std::mem::take(secrets).into_vec();
        let mut index_by_secret: HashMap<Box<str>, usize> = HashMap::new();
        for (index, secret) in masked.iter().enumerate() {
            index_by_secret.entry(secret.clone()).or_insert(index);
        }
        for text in texts {
            let runs = self.runs(text);
            if runs.is_empty() {
                continue;
            }
            let is_json = serde_json::from_str::<serde::de::IgnoredAny>(text).is_ok();
            let mut out = String::with_capacity(text.len());
            let mut done = 0;
            for Run {
                start, end, rule, ..
            } in runs
            {
                let run = &text[start..end];
                // A run of a JSON text that doesn't read as string text, as one holding a bare `"`
                // would, spans the JSON's structure: masking it would break the JSON.
                let secret = if is_json {
                    let Some(decoded) = decoded_json_text(run) else {
                        continue;
                    };
                    decoded
                } else {
                    run.to_owned()
                };
                let index = *index_by_secret
                    .entry(secret.into())
                    .or_insert_with_key(|secret| {
                        masked.push(secret.clone());
                        masked.len() - 1
                    });
                out.push_str(&text[done..start]);
                write!(out, "{}", Placeholder::new(&self.rules[rule], index))
                    .expect("writing to a String");
                done = end;
            }
            out.push_str(&text[done..]);
            *text = out.into();
        }
        *secrets = masked.into();
    }

    /// Whether [`Self::mask_label`] would mask any part of `text`.
    pub fn would_mask(&self, text: &str) -> bool {
        !self.runs(text).is_empty()
    }

    /// Masks the runs [`Self::mask`] would in `label`, a text whose row keeps no secrets, such as a
    /// session's title. Each becomes `[secret:<rule>]`, with no index, since nothing reveals it.
    pub fn mask_label<L: AsRef<str> + From<String>>(&self, label: &mut L) {
        let text = label.as_ref();
        let runs = self.runs(text);
        if runs.is_empty() {
            return;
        }
        let mut out = String::with_capacity(text.len());
        let mut done = 0;
        for Run {
            start, end, rule, ..
        } in runs
        {
            out.push_str(&text[done..start]);
            write!(out, "[secret:{}]", rule_name(&self.rules[rule])).expect("writing to a String");
            done = end;
        }
        out.push_str(&text[done..]);
        *label = out.into();
    }

    /// The runs of `text` to mask, in order and apart.
    ///
    /// Takes time in proportion to `text`, whatever the secrets: a page an agent fetched may hold
    /// a hundred thousand of them, or one that repeats itself.
    fn runs(&self, text: &str) -> Vec<Run> {
        let bytes = text.as_bytes();
        let escape_starts = LazyCell::new(|| escape_starts(bytes));
        let mut runs: Vec<Run> = Vec::new();
        for start in 0..bytes.len() {
            let piece = bytes[start..]
                .first_chunk::<PIECE_BYTES>()
                .and_then(|piece| self.pieces.get(piece));
            if piece.is_none() && !self.has_spelling_under_piece {
                continue;
            }

            // A piece may cut a character, and a run keeps an escape whole: it starts at the
            // backslash of one it would start inside, and ends past a `\uXXXX` or before a
            // backslash and its byte, which may be the `\"` that closes a string.
            let run_start = {
                let start = text.floor_char_boundary(start);
                escape_around(bytes, &escape_starts, start).map_or(start, Escape::start)
            };
            let run_end = |end| {
                let end = text.ceil_char_boundary(end);
                match escape_around(bytes, &escape_starts, end) {
                    Some(Escape::Byte { start }) => start,
                    Some(Escape::Unicode { start }) => start + UNICODE_ESCAPE_BYTES,
                    None => end,
                }
            };

            // Where a run opens, its rule is the longest copy's. Inside one, the pieces of a copy
            // over `PIECE_RUN_BYTES_MIN` already cover it, so only a shorter one is looked for:
            // a secret that repeats itself would be walked to its end from every place.
            let is_opening = runs
                .last()
                .is_none_or(|run| run_start >= run.end || run_start == run.start);
            let copy_end_max = if is_opening {
                bytes.len()
            } else {
                bytes.len().min(start + PIECE_RUN_BYTES_MIN)
            };
            let search = Input::new(bytes)
                .range(start..copy_end_max)
                .anchored(Anchored::Yes);
            let copy = self.copies.find(search).map(|copy| Run {
                start: run_start,
                end: run_end(copy.end()),
                rule: self.spellings[copy.pattern().as_usize()],
                rule_end: run_end(copy.end()),
                is_whole: true,
            });
            let piece = piece.map(|&rule| Run {
                start: run_start,
                end: run_end(start + PIECE_BYTES),
                rule,
                rule_end: run_end(start + PIECE_BYTES),
                is_whole: false,
            });
            let found = copy.into_iter().chain(piece);
            for next in found.filter(|next| next.start < next.end) {
                match runs.last_mut() {
                    Some(run) if next.start < run.end => run.join(next),
                    _ => runs.push(next),
                }
            }
        }
        runs.retain(|run| run.is_whole || run.end - run.start >= PIECE_RUN_BYTES_MIN);
        runs
    }
}

/// A run of a text to mask, and the rule it masks under.
#[derive(Clone, Copy, Debug)]
struct Run {
    /// Its first byte.
    start: usize,
    /// The byte after its last.
    end: usize,
    /// The rule, by its index in [`RecordSecrets::rules`].
    rule: usize,
    /// The byte after the last of the copy or piece that gave it its rule.
    rule_end: usize,
    /// Whether it holds a whole copy of a spelling, not only pieces.
    is_whole: bool,
}

impl Run {
    /// Takes in `next`, which overlaps this run and starts no earlier. Of two that start together,
    /// the longer gives the rule, then the one whose rule the record tagged first.
    fn join(&mut self, next: Self) {
        if next.start == self.start
            && (Reverse(next.rule_end), next.rule) < (Reverse(self.rule_end), self.rule)
        {
            self.rule = next.rule;
            self.rule_end = next.rule_end;
        }
        self.end = self.end.max(next.end);
        self.is_whole |= next.is_whole;
    }
}

/// The bytes of a `\uXXXX` escape.
const UNICODE_ESCAPE_BYTES: usize = 6;

/// A backslash escape in JSON text, by the place of its backslash.
#[derive(Clone, Copy, Debug)]
enum Escape {
    /// A backslash and the one byte it escapes, such as the `\"` that may close a string.
    Byte { start: usize },
    /// A `\uXXXX`.
    Unicode { start: usize },
}

impl Escape {
    const fn start(self) -> usize {
        match self {
            Self::Byte { start } | Self::Unicode { start } => start,
        }
    }
}

/// The escape that the place `at` falls inside, past its backslash; `None` when it is inside
/// none. `escape_starts` is [`escape_starts`] of `bytes`.
fn escape_around(bytes: &[u8], escape_starts: &[bool], at: usize) -> Option<Escape> {
    let start = (at.saturating_sub(UNICODE_ESCAPE_BYTES - 1)..at)
        .rev()
        .find(|&start| escape_starts[start])?;
    let is_unicode = bytes.get(start + 1) == Some(&b'u')
        && bytes
            .get(start + 2..start + UNICODE_ESCAPE_BYTES)
            .is_some_and(|hex| hex.iter().all(u8::is_ascii_hexdigit));
    if is_unicode {
        (at < start + UNICODE_ESCAPE_BYTES).then_some(Escape::Unicode { start })
    } else {
        (at == start + 1).then_some(Escape::Byte { start })
    }
}

/// Whether each of `bytes` is a backslash that starts an escape: one that no escape before it takes.
fn escape_starts(bytes: &[u8]) -> Vec<bool> {
    let mut is_after_start = false;
    bytes
        .iter()
        .map(|&byte| {
            is_after_start = byte == b'\\' && !is_after_start;
            is_after_start
        })
        .collect()
}

/// The text a masked run becomes: `[secret:<rule>:<index>]`, naming the rule that tagged it and
/// its index in the row's secrets. The one place it is spelled and read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Placeholder<'a> {
    /// The rule, or `unknown` for one with a byte that could end the placeholder.
    pub rule: &'a str,
    /// The index in the row's secrets.
    pub index: usize,
}

impl<'a> Placeholder<'a> {
    /// The placeholder of the `index`th secret, tagged by `rule`.
    fn new(rule: &'a str, index: usize) -> Self {
        Self {
            rule: rule_name(rule),
            index,
        }
    }

    /// Each placeholder in `text`, with its byte range.
    pub fn find_all(text: &'a str) -> impl Iterator<Item = (Range<usize>, Self)> {
        text.match_indices("[secret:")
            .filter_map(move |(start, opening)| {
                let rest = &text[start + opening.len()..];
                let rule_length = rest.bytes().take_while(|&byte| is_rule_byte(byte)).count();
                let (rule, rest) = rest.split_at(rule_length);
                let digits = rest.strip_prefix(':')?;
                let digit_count = digits.bytes().take_while(u8::is_ascii_digit).count();
                let index = digits[..digit_count].parse().ok()?;
                digits[digit_count..].starts_with(']').then(|| {
                    let end = start + opening.len() + rule_length + 1 + digit_count + 1;
                    (start..end, Self { rule, index })
                })
            })
    }
}

impl std::fmt::Display for Placeholder<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[secret:{}:{}]", self.rule, self.index)
    }
}

/// `rule` as a placeholder spells it. A tag reaches the server from any sender, so a rule with a
/// byte that could end the placeholder or a JSON string is spelled `unknown`.
fn rule_name(rule: &str) -> &str {
    if !rule.is_empty() && rule.bytes().all(is_rule_byte) {
        rule
    } else {
        "unknown"
    }
}

/// Whether `byte` may sit in a placeholder's rule.
const fn is_rule_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'
}

/// `text`, then each JSON string decoding of it in turn, then each of those encoded as JSON
/// string text once and twice: the spellings a value takes between a raw field and a column.
fn spellings_of(text: &str) -> Vec<String> {
    let mut decoded = vec![text.to_owned()];
    // A range that ends inside an escape, as a token's on the backslash of the `\"` after it does,
    // reads as JSON text only without that escape's start.
    let escape_starts = escape_starts(text.as_bytes());
    if let Some(escape) = escape_around(text.as_bytes(), &escape_starts, text.len()) {
        decoded.push(text[..escape.start()].to_owned());
    }
    let decodings_end = decoded.len() + DECODINGS_MAX;
    while decoded.len() < decodings_end
        && let Some(last) = decoded.last()
        && let Some(next) = decoded_json_text(last)
        && next != *last
    {
        decoded.push(next);
    }
    let encoded: Vec<String> = decoded
        .iter()
        .flat_map(|text| {
            let once = encoded(text);
            let twice = encoded(&once);
            [once, twice]
        })
        .collect();
    let mut spellings: Vec<String> = Vec::new();
    for spelling in decoded.into_iter().chain(encoded) {
        if !spelling.is_empty() && !spellings.contains(&spelling) {
            spellings.push(spelling);
        }
    }
    spellings
}

/// `text` read as the inside of a JSON string, its escapes decoded; `None` when it doesn't read as
/// one. The reveal serves a value masked out of a row's JSON so.
pub fn decoded_json_text(text: &str) -> Option<String> {
    serde_json::from_str(&format!("\"{text}\"")).ok()
}

/// `text` as the inside of a JSON string.
fn encoded(text: &str) -> String {
    let quoted = serde_json::to_string(text).expect("a string always encodes");
    quoted[1..quoted.len() - 1].to_owned()
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use proptest::prelude::*;

    use super::*;
    use crate::tests::{ALNUM, token};

    /// A synthetic secret, built at run time so no secret-shaped literal sits in the source.
    fn secret() -> String {
        format!("tok_{}", token(ALNUM, 24))
    }

    fn tagged<'a>(rule: &str, text: &'a str) -> TaggedText<'a> {
        TaggedText {
            rule: rule.into(),
            text,
        }
    }

    /// A row's texts once masked, and the secrets it keeps.
    #[derive(Debug, PartialEq, Eq)]
    struct Masked {
        texts: Vec<String>,
        kept: Vec<String>,
    }

    fn masked(secrets: &RecordSecrets, texts: &[&str]) -> Masked {
        let mut texts: Vec<Box<str>> = texts.iter().map(|&text| text.into()).collect();
        let mut kept: Box<[Box<str>]> = Box::default();
        secrets.mask(ContentMut {
            texts: texts.iter_mut().collect(),
            secrets: &mut kept,
        });
        Masked {
            texts: texts.into_iter().map(String::from).collect(),
            kept: kept.into_iter().map(String::from).collect(),
        }
    }

    /// `text`, masked from `original`, with each placeholder replaced by the secret it names, as
    /// JSON string text when `original` is JSON.
    fn revealed(text: &str, secrets: &[String], original: &str) -> String {
        let is_json = serde_json::from_str::<serde::de::IgnoredAny>(original).is_ok();
        let secrets: Vec<String> = secrets
            .iter()
            .map(|secret| {
                if is_json {
                    encoded(secret)
                } else {
                    secret.clone()
                }
            })
            .collect();
        secrets
            .iter()
            .enumerate()
            .fold(text.to_owned(), |text, (index, secret)| {
                let placeholder = format!(":{index}]");
                let mut out = String::new();
                let mut rest = text.as_str();
                while let Some(at) = rest.find("[secret:") {
                    let Some(close) = rest[at..].find(']').map(|close| at + close + 1) else {
                        break;
                    };
                    out.push_str(&rest[..at]);
                    let mask = &rest[at..close];
                    if mask.ends_with(&placeholder) {
                        out.push_str(secret);
                    } else {
                        out.push_str(mask);
                    }
                    rest = &rest[close..];
                }
                out.push_str(rest);
                out
            })
    }

    #[test]
    fn a_tag_names_a_range_of_its_attribute_or_of_the_body() {
        let secret = secret();
        let attributes = BTreeMap::from([
            ("command".to_owned(), format!("curl -u {secret}")),
            (
                "scry.secret.0".to_owned(),
                format!("curl-auth 8..{} command", 8 + secret.len()),
            ),
            (
                "scry.secret.1".to_owned(),
                format!("generic-api-key 4..{} Body", 4 + secret.len()),
            ),
            ("scry.secret.2".to_owned(), "spelled wrong".to_owned()),
            (
                "scry.secret.3".to_owned(),
                "generic-api-key 0..9 missing".to_owned(),
            ),
            (
                "scry.secret.4".to_owned(),
                "generic-api-key 0..999 command".to_owned(),
            ),
        ]);
        let body = format!("key={secret}");
        assert_eq!(
            TaggedText::in_log(&attributes, &body).collect::<Vec<_>>(),
            [
                tagged("curl-auth", &secret),
                tagged("generic-api-key", &secret)
            ]
        );
        assert_eq!(
            TaggedText::in_attributes(&attributes).collect::<Vec<_>>(),
            [tagged("curl-auth", &secret)]
        );
    }

    #[test]
    fn repeated_tags_search_once_and_mask_every_copy() {
        let value = secret();
        let tags = (0..256).map(|_| tagged("host-secret", &value));
        let secrets = RecordSecrets::new(tags).expect("a tagged value");
        assert_eq!(secrets.spellings.len(), 1);
        let text = format!("{value} {value}");
        assert_eq!(
            masked(&secrets, &[&text]),
            Masked {
                texts: vec!["[secret:host-secret:0] [secret:host-secret:0]".to_owned()],
                kept: vec![value],
            }
        );
    }

    #[test]
    fn equal_spans_mask_every_copy_under_the_first_rule() {
        let value = "x".repeat(40);
        let body = format!("{value} {value} ");
        let attributes = ["a", "b", "a", "b"]
            .into_iter()
            .enumerate()
            .map(|(index, rule)| {
                (
                    format!("{SECRET_PREFIX}{index}"),
                    format!("{rule} 0..{} Body", value.len()),
                )
            })
            .collect();
        let secrets =
            RecordSecrets::new(TaggedText::in_log(&attributes, &body)).expect("body tags");
        assert_eq!(
            masked(&secrets, &[&body]),
            Masked {
                texts: vec!["[secret:a:0] [secret:a:0] ".to_owned()],
                kept: vec![value],
            }
        );
    }

    #[test]
    fn every_copy_in_every_text_is_masked_under_one_index_per_secret() {
        let (first, second) = (secret(), format!("ghp_{}", token(ALNUM, 36)));
        let secrets = RecordSecrets::new([
            tagged("generic-api-key", &first),
            tagged("github-pat", &second),
        ])
        .expect("two secrets");
        let blocks = format!(r#"[{{"type":"text","text":"a {first} b {second} c {first}"}}]"#);
        let text = format!("a {first} b {second} c {first}");
        assert_eq!(
            masked(&secrets, &[&blocks, &text, "none here"]),
            Masked {
                texts: vec![
                    r#"[{"type":"text","text":"a [secret:generic-api-key:0] b [secret:github-pat:1] c [secret:generic-api-key:0]"}]"#.to_owned(),
                    "a [secret:generic-api-key:0] b [secret:github-pat:1] c [secret:generic-api-key:0]".to_owned(),
                    "none here".to_owned(),
                ],
                kept: vec![first, second]
            }
        );
    }

    #[test]
    fn a_value_tagged_in_json_text_is_masked_in_every_spelling_a_column_holds() {
        let key = format!(
            "-----BEGIN KEY-----\n{}\n-----END KEY-----",
            token(ALNUM, 40)
        );
        let in_line = encoded(&key);
        let in_arguments = encoded(&in_line);
        let secrets = RecordSecrets::new([tagged("private-key", &in_arguments)]).expect("a secret");
        let Masked { texts, kept } = masked(&secrets, &[&key, &in_line, &in_arguments]);
        assert_eq!(
            texts,
            [
                "[secret:private-key:0]",
                "[secret:private-key:1]",
                "[secret:private-key:2]"
            ]
        );
        assert_eq!(kept, [key, in_line, in_arguments]);
    }

    #[test]
    fn overlapping_copies_mask_as_one_run() {
        let secrets = RecordSecrets::new([tagged("test-rule", "abab")]).expect("a secret");
        assert_eq!(
            masked(&secrets, &["x ababab y"]),
            Masked {
                texts: vec!["x [secret:test-rule:0] y".to_owned()],
                kept: vec!["ababab".to_owned()]
            }
        );
    }

    #[test]
    fn a_rule_that_could_end_a_placeholder_is_spelled_unknown() {
        let secret = secret();
        let secrets = RecordSecrets::new([tagged(r#"a"]b"#, &secret)]).expect("a secret");
        assert_eq!(masked(&secrets, &[&secret]).texts, ["[secret:unknown:0]"]);
    }

    #[test]
    fn a_copy_a_normalizer_cut_or_templated_masks_its_pieces() {
        let tail = token(ALNUM, 24);
        // Spelled in parts, so no secret-shaped literal sits in the source.
        let prefix = ["xo", "xb"].concat();
        let token = format!("{prefix}-1234567890123-1234567890123-{tail}");
        let secrets = RecordSecrets::new([tagged("slack-bot-token", &token)]).expect("a secret");
        let template = format!("auth failed for xoxb-<num>-<num>-{tail}");
        let cut = format!("value: {}", &token[..20]);
        let Masked { texts, .. } = masked(&secrets, &[&template, &cut]);
        assert_eq!(
            texts,
            [
                "auth failed for xoxb-<num>-<num>[secret:slack-bot-token:0]",
                "value: [secret:slack-bot-token:1]"
            ]
        );
    }

    #[test]
    fn a_placeholder_reads_back_as_written_and_nothing_else_reads_as_one() {
        let written = Placeholder::new("github-pat", 12).to_string();
        let text = format!("a {written} b [secret: tok] [secret:x:y] [secret:x:1");
        let found: Vec<_> = Placeholder::find_all(&text).collect();
        assert_eq!(
            found,
            [(
                2..2 + written.len(),
                Placeholder {
                    rule: "github-pat",
                    index: 12
                }
            )]
        );
        assert_eq!(
            Placeholder::new(r#"a"]b"#, 0).to_string(),
            "[secret:unknown:0]"
        );
    }

    #[test]
    fn a_secret_a_json_text_holds_escaped_and_a_plain_one_holds_as_is_is_one_secret() {
        let path = format!(r"C:\new\keys\{}", token(ALNUM, 24));
        let blocks = serde_json::json!([{ "type": "text", "text": path }]).to_string();
        let secrets =
            RecordSecrets::new([tagged("generic-api-key", &encoded(&path))]).expect("a secret");
        assert_eq!(
            masked(&secrets, &[&blocks, &path]),
            Masked {
                texts: vec![
                    r#"[{"text":"[secret:generic-api-key:0]","type":"text"}]"#.to_owned(),
                    "[secret:generic-api-key:0]".to_owned(),
                ],
                kept: vec![path],
            }
        );
    }

    #[test]
    fn a_label_is_masked_without_an_index() {
        let value = secret();
        let secrets = RecordSecrets::new([tagged("test-rule", &value)]).expect("a secret");
        let mut label: Box<str> = format!("rotate {value}, then {value}").into();
        secrets.mask_label(&mut label);
        assert_eq!(
            &*label,
            "rotate [secret:test-rule], then [secret:test-rule]"
        );
        assert_eq!(Placeholder::find_all(&label).count(), 0);
    }

    #[test]
    fn a_word_a_tagged_value_shares_with_ordinary_text_stays() {
        let flag = "streaming-tokens-2026-01-02";
        let secrets = RecordSecrets::new([tagged("generic-api-key", flag)]).expect("a secret");
        let Masked { texts, .. } = masked(&secrets, &[&format!("streaming works; {flag}")]);
        assert_eq!(texts, ["streaming works; [secret:generic-api-key:0]"]);
    }

    #[test]
    fn a_range_ending_on_an_escapes_backslash_masks_the_value_and_keeps_the_json() {
        let jwt = format!(
            "eyJ{}.eyJ{}.{}",
            token(ALNUM, 20),
            token(ALNUM, 30),
            token(ALNUM, 43)
        );
        let result = format!(r#"{{"access_token":"{jwt}"}}"#);
        let line = encoded(&result);
        // The rule's range runs on to the backslash of the `\"` that closes the token.
        let start = line.find("eyJ").expect("the token");
        let tagged_text = &line[start..=start + jwt.len()];
        assert!(tagged_text.ends_with('\\'));
        let secrets = RecordSecrets::new([tagged("jwt", tagged_text)]).expect("a secret");
        let Masked { texts, .. } = masked(&secrets, &[&line, &result]);
        assert!(texts.iter().all(|text| !text.contains(&jwt)), "{texts:?}");
        let decoded: String =
            serde_json::from_str(&format!("\"{}\"", texts[0])).expect("still a JSON string");
        assert_eq!(decoded, texts[1]);
    }

    /// A page an agent fetched may hold 75,000 tokens, or one secret that repeats itself for a
    /// megabyte; a search per secret, or from every place to a copy's end, takes minutes on them.
    #[test]
    fn a_text_dense_with_secrets_masks_in_bounded_time() {
        let tokens: Vec<String> = (0..75_000_u32)
            .map(|n| format!("tok_{}_{n:08}", token(ALNUM, 24)))
            .collect();
        let many = tokens.join(" ");
        let repeating = [
            "x", r"\", r"
",
        ]
        .map(|unit| unit.repeat(1 << 20));
        let texts = std::iter::once((&many, tokens.iter().collect::<Vec<_>>()))
            .chain(repeating.iter().map(|text| (text, vec![text])));
        for (text, values) in texts {
            let secrets = RecordSecrets::new(values.iter().map(|value| tagged("test-rule", value)))
                .expect("a secret");

            #[expect(clippy::disallowed_methods, reason = "the test times the masking")]
            let start = Instant::now();
            let Masked { kept, .. } = masked(&secrets, &[text]);
            let elapsed = start.elapsed();

            assert_eq!(kept.len(), values.len());
            // Under 2 s in a dev build.
            assert!(elapsed < Duration::from_secs(30), "{elapsed:?}");
        }
    }

    proptest! {
        // Putting each masked secret back gives the text as it was, and no copy stays unmasked.
        #[test]
        fn revealing_every_placeholder_gives_the_text_back(
            text in "[a-z0-9 \"\\\\]{0,60}",
            // A value's last backslash in a column that isn't JSON text stays: masking can't tell
            // it from one that opens an escape.
            value in "[a-z0-9\"\\\\]{0,7}[a-z0-9\"]",
        ) {
            let secrets = RecordSecrets::new([tagged("test-rule", &value)]).expect("a secret");
            // A text that is JSON masks by JSON's rules, which the next property checks.
            prop_assume!(serde_json::from_str::<serde::de::IgnoredAny>(&text).is_err());
            let Masked { texts, kept } = masked(&secrets, &[&text]);
            prop_assert_eq!(revealed(&texts[0], &kept, &text), text);
            let mut pieces = texts[0].split("[secret:test-rule:");
            let before = pieces.next().unwrap_or_default();
            let after = pieces.map(|piece| piece.split_once(']').map_or("", |(_, rest)| rest));
            for piece in std::iter::once(before).chain(after) {
                prop_assert!(!piece.contains(&*value), "{piece:?}");
            }
        }

        // A range of any JSON string text, as a rule's range of a JSON line is, masks to JSON
        // string text that still reads.
        #[test]
        fn masking_a_range_of_json_text_keeps_it_json(
            text in any::<String>().prop_filter("not empty", |text| !text.is_empty()),
            first in any::<prop::sample::Index>(),
            length in any::<prop::sample::Index>(),
        ) {
            let json = encoded(&text);
            let start = json.floor_char_boundary(first.index(json.len()));
            let end = json.ceil_char_boundary(start + 1 + length.index(json.len() - start));
            let secrets = RecordSecrets::new([tagged("test-rule", &json[start..end])]).expect("a secret");
            let Masked { texts, kept } = masked(&secrets, &[&json]);
            prop_assert!(serde_json::from_str::<String>(&format!("\"{}\"", texts[0])).is_ok(), "{:?}", texts[0]);
            prop_assert_eq!(revealed(&texts[0], &kept, &json), json);
        }
    }
}
