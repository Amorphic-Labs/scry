//! Finds the secrets in a record's text before it leaves the host, and tags where they are. No
//! record is altered: a secret stays in the raw record, and [`RecordSecrets`] masks it in the
//! content rows made from it. A secret value never appears in a match, a `Debug` print, a log
//! line or an error.

mod mask;
mod rules;

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::str::FromStr;

use scry_schema::SECRET_PREFIX;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::rules::RuleSet;

pub use crate::mask::{Placeholder, RecordSecrets, TaggedText, decoded_json_text};
pub use crate::rules::HOST_SECRET;

/// The secret rules a scan runs and the values it ignores. It says where a text's secrets are and
/// never alters the text.
#[derive(Debug)]
pub struct Policy {
    rules: RuleSet,
    ignored: HashSet<SecretFingerprint>,
}

impl Policy {
    /// The local profile: gitleaks' rules with scry's changes, plus an entropy check.
    ///
    /// Compiles every rule, so build it once per process and share it. Panics only if the
    /// vendored rules are defective, which the crate's tests catch.
    pub fn local() -> Self {
        Self::local_on_host(&[], &[])
    }

    /// The local profile on a host that holds `secrets`, which rule [`HOST_SECRET`] tags
    /// wherever they appear, and whose config ignores the values of the `ignored` secret
    /// fingerprints. No secret shows in its `Debug` print.
    pub fn local_on_host(secrets: &[&str], ignored: &[SecretFingerprint]) -> Self {
        Self {
            rules: RuleSet::local(secrets),
            ignored: ignored.iter().copied().collect(),
        }
    }

    /// The secrets in `text` to tag, in byte order: every match but those whose value config
    /// ignores. Never alters `text`.
    ///
    /// Costs grow with the text's length times the rules its keywords trigger, about 5 MB/s
    /// at worst, so one 8 MiB record takes under 2 s in a release build. Async callers run it off
    /// the runtime, on one thread that lasts: each thread that scans makes the rules keep about
    /// 10 MiB of matching state until the policy is dropped.
    pub fn scan(&self, text: &[u8]) -> Vec<SecretMatch> {
        self.scan_values(text)
            .tagged
            .into_iter()
            .map(|(secret_match, _)| secret_match)
            .collect()
    }

    /// The secrets in `text`, split into those to tag, each with its value's secret
    /// fingerprint, and those whose value config ignores. Costs what [`Self::scan`] does.
    pub fn scan_values(&self, text: &[u8]) -> ValueScan {
        let mut scan = ValueScan::default();
        for secret_match in self.rules.scan(text) {
            let fingerprint = SecretFingerprint::of(&text[secret_match.span.clone()]);
            if self.ignored.contains(&fingerprint) {
                scan.suppressed.push(secret_match);
            } else {
                scan.tagged.push((secret_match, fingerprint));
            }
        }
        scan
    }
}

/// One text's secrets, by whether config ignores their value; each list in byte order.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ValueScan {
    /// The matches to tag, each with its value's secret fingerprint.
    pub tagged: Vec<(SecretMatch, SecretFingerprint)>,
    /// The matches whose value config ignores, which take no tag.
    pub suppressed: Vec<SecretMatch>,
}

/// A value's secret fingerprint, the SHA-256 of its bytes, spelled as 64 lowercase hex digits: it
/// names a value without holding it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct SecretFingerprint([u8; 32]);

impl SecretFingerprint {
    /// The secret fingerprint of `value`.
    pub fn of(value: &[u8]) -> Self {
        Self(Sha256::digest(value).into())
    }
}

impl fmt::Display for SecretFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

/// Text that isn't a secret fingerprint's spelling.
#[derive(Debug, thiserror::Error)]
#[error("a secret fingerprint is 64 lowercase hex digits, as `scry fingerprint` prints it")]
pub struct InvalidSecretFingerprintError;

impl FromStr for SecretFingerprint {
    type Err = InvalidSecretFingerprintError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let nibble = |digit: u8| match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        };
        let digits = text.as_bytes();
        if digits.len() != 64 {
            return Err(InvalidSecretFingerprintError);
        }
        let mut bytes = [0; 32];
        for (byte, [high, low]) in bytes.iter_mut().zip(digits.as_chunks::<2>().0) {
            *byte = nibble(*high)
                .zip(nibble(*low))
                .map(|(high, low)| high << 4 | low)
                .ok_or(InvalidSecretFingerprintError)?;
        }
        Ok(Self(bytes))
    }
}

impl Serialize for SecretFingerprint {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for SecretFingerprint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse().map_err(serde::de::Error::custom)
    }
}

/// One secret found in a field: which rule matched and where. Holds no part of the secret.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretMatch {
    /// The rule's id: a gitleaks rule's (`aws-access-token`), or [`HOST_SECRET`].
    pub rule: Box<str>,
    /// The secret's byte range in the scanned text: the rule's secret group when it has one,
    /// else its first non-empty capture group, else the whole match. In valid UTF-8 it starts
    /// and ends on character boundaries.
    pub span: Range<usize>,
}

impl SecretMatch {
    /// The `scry.secret.*` attribute that tags this match, as a (key, value) pair: `field` is
    /// the scanned field and `index` numbers the record's matches from 0, so two matches never
    /// share a key. The one place these keys and values are spelled.
    ///
    /// The key is [`SECRET_PREFIX`] then the index (`scry.secret.0`), and the value
    /// `<rule> <start>..<end> <field>`, for example `github-pat 12..52 Body`: rule ids and
    /// spans hold no space, so the field is everything after the second one.
    pub fn to_attribute(&self, field: TaggedField<'_>, index: usize) -> (String, String) {
        let Self { rule, span } = self;
        (
            format!("{SECRET_PREFIX}{index}"),
            format!("{rule} {}..{} {}", span.start, span.end, field.as_str()),
        )
    }

    /// The tag whose value, as [`Self::to_attribute`] spells it, is `value`; `None` when it
    /// isn't such a value.
    pub fn from_attribute(value: &str) -> Option<SecretTag<'_>> {
        let (rule, rest) = value.split_once(' ')?;
        let (span, field) = rest.split_once(' ')?;
        let (start, end) = span.split_once("..")?;
        let span = start.parse().ok()?..end.parse().ok()?;
        (!rule.is_empty() && !field.is_empty() && span.start < span.end).then(|| SecretTag {
            secret_match: Self {
                rule: rule.into(),
                span,
            },
            field: TaggedField::from_text(field),
        })
    }
}

/// The field a tag names: a log's body, or an attribute of the map the tag sits in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaggedField<'a> {
    /// A log's body, spelled `Body`. An attribute keyed `Body` is spelled the same, so a tag
    /// read back as this may name either, and a span's tag reading so names the attribute.
    Body,
    /// The attribute of this key.
    Attribute(&'a str),
}

impl<'a> TaggedField<'a> {
    /// The text a tag spells the field with.
    pub const fn as_str(self) -> &'a str {
        match self {
            Self::Body => "Body",
            Self::Attribute(key) => key,
        }
    }

    /// The field a tag spells as `text`.
    fn from_text(text: &'a str) -> Self {
        if text == Self::Body.as_str() {
            Self::Body
        } else {
            Self::Attribute(text)
        }
    }
}

/// A `scry.secret.*` tag read back: the match and the field it sits in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretTag<'a> {
    /// The match.
    pub secret_match: SecretMatch,
    /// Its field.
    pub field: TaggedField<'a>,
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;
    use std::time::{Duration, Instant};

    use proptest::prelude::*;

    use super::*;

    static LOCAL: LazyLock<Policy> = LazyLock::new(Policy::local);

    /// A deterministic high-entropy token of `len` characters from `alphabet`. Tests build
    /// their synthetic secrets at run time, so no secret-shaped literal sits in the source.
    pub(super) fn token(alphabet: &str, len: usize) -> String {
        let alphabet = alphabet.as_bytes();
        (0..len)
            .map(|i| char::from(alphabet[(i * 7 + i * i * 3 + 5) % alphabet.len()]))
            .collect()
    }

    pub(super) const ALNUM: &str = "0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";
    const BASE32: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

    fn github_pat() -> String {
        format!("ghp_{}", token(ALNUM, 36))
    }

    /// Each match as (rule, secret text), in the order `scan` returns them.
    fn found(text: &str) -> Vec<(String, String)> {
        LOCAL
            .scan(text.as_bytes())
            .into_iter()
            .map(|m| (m.rule.to_string(), text[m.span].to_owned()))
            .collect()
    }

    fn one(rule: &str, secret: &str) -> Vec<(String, String)> {
        vec![(rule.to_owned(), secret.to_owned())]
    }

    #[test]
    fn a_secret_is_found_with_its_byte_range() {
        let pat = github_pat();
        let text = format!("export GITHUB_TOKEN={pat}\nmore");
        let matches = LOCAL.scan(text.as_bytes());
        assert_eq!(
            matches,
            [SecretMatch {
                rule: "github-pat".into(),
                span: 20..60,
            }]
        );
    }

    #[test]
    fn a_secret_amid_invalid_utf8_is_found() {
        let pat = github_pat();
        let mut text = vec![0xff, b' '];
        text.extend_from_slice(pat.as_bytes());
        text.extend_from_slice(&[b' ', 0xfe]);
        let rules: Vec<_> = LOCAL.scan(&text).into_iter().map(|m| m.rule).collect();
        assert_eq!(rules, [Box::from("github-pat")]);
    }

    #[test]
    fn a_low_entropy_match_is_dropped() {
        assert_eq!(found(&format!("ghp_{}", "a".repeat(36))), []);
    }

    #[test]
    fn the_secret_group_is_the_span() {
        let secret = token("abcdefghijklmnopqrstuvwxyz0123456789", 40);
        assert_eq!(
            found(&format!("sonar_token = \"{secret}\"")),
            one("sonar-api-token", &secret)
        );
    }

    #[test]
    fn a_rule_allowlist_clears_its_match() {
        let real = format!("AKIA{}", token(BASE32, 16));
        let example = format!("AKIA{}EXAMPLE", token(BASE32, 9));
        assert_eq!(found(&real), one("aws-access-token", &real));
        assert_eq!(found(&example), []);
    }

    #[test]
    fn a_stopword_clears_a_generic_match() {
        let secret = format!("{}abcdefghijklmnopqrstuvwxyz", token(ALNUM, 8));
        assert_eq!(found(&format!("password = \"{secret}\"")), []);
    }

    #[test]
    fn a_line_allowlist_clears_a_generic_match() {
        let secret = token(ALNUM, 24);
        assert_eq!(
            found(&format!("password = \"{secret}\"")),
            one("generic-api-key", &secret)
        );
        assert_eq!(
            found(&format!("RUN --mount=type=secret, password = \"{secret}\"")),
            []
        );
    }

    #[test]
    fn a_match_allowlist_clears_a_generic_match() {
        let secret = token(ALNUM, 24);
        assert_eq!(found(&format!("access_id = \"{secret}\"")), []);
        // The allowlist tests the match, not its line.
        let text = format!("access_id x; password = \"{secret}\"");
        assert_eq!(found(&text), one("generic-api-key", &secret));
    }

    #[test]
    fn a_line_allowlist_reads_only_its_own_line() {
        let secret = token(ALNUM, 24);
        let rule = one("generic-api-key", &secret);
        let assignment = format!("password = \"{secret}\"");
        // A JSON string's escaped newline ends a line too.
        assert_eq!(
            found(&format!("RUN --mount=type=secret,\\n{assignment}")),
            rule
        );
        assert_eq!(
            found(&format!("RUN --mount=type=secret,\\r{assignment}")),
            rule
        );
        let far = format!("RUN --mount=type=secret, {} {assignment}", "x".repeat(2048));
        assert_eq!(found(&far), rule);
    }

    /// An unquoted secret's match ends by consuming the line end after it, which must still
    /// end its line.
    #[test]
    fn a_line_ends_at_a_line_end_its_match_consumes() {
        let secret = token(ALNUM, 24);
        let rule = one("generic-api-key", &secret);
        let cases = [
            ("\\n", rule.clone()),
            ("\\r", rule.clone()),
            ("\n", rule),
            (" ", vec![]),
        ];
        for (end, expected) in cases {
            let text = format!("password = {secret}{end}RUN --mount=type=secret,");
            assert_eq!(found(&text), expected, "{end:?}");
        }
    }

    /// Raw stores a transcript as JSON lines, so a tool result's text reaches the sanitizer with
    /// its quotes as `\"` and its newlines as `\n`.
    #[test]
    fn a_token_in_json_escaped_text_is_tagged() {
        let key = format!("sk-ant-api03-{}AA", token(&format!("{ALNUM}_-"), 93));
        let tagged = [
            ("", ""),
            (r#"{"apiKey":""#, r#""}"#),
            (r#"{\"apiKey\":\""#, r#"\"}"#),
            (r"a\n", r"\nb"),
            ("", r"\\"),
            ("", r"\t"),
            ("", "\""),
        ];
        for (before, after) in tagged {
            assert_eq!(
                found(&format!("{before}{key}{after}")),
                one("anthropic-api-key", &key),
                "{before}{after}"
            );
        }
        // A base64url character after the key makes it a longer token.
        assert_eq!(found(&format!("{key}x")), []);
    }

    /// A prefixed rule starts with `\b`, which a literal `\n`'s `n` fails; `npm-access-token`
    /// also starts with `(?i)`.
    #[test]
    fn a_prefixed_token_after_a_json_escape_is_tagged() {
        let tokens = [
            ("npm-access-token", format!("npm_{}", token(ALNUM, 36))),
            ("infracost-api-token", format!("ico-{}", token(ALNUM, 32))),
        ];
        for (rule, secret) in tokens {
            for (before, after) in [(r#"{\"k\":\""#, r#"\"}"#), (r"a\n", r"\nb")] {
                assert_eq!(
                    found(&format!("{before}{secret}{after}")),
                    one(rule, &secret),
                    "{rule} {before}{after}"
                );
            }
        }
    }

    /// A keyed rule skips quotes between its key, its separator and its value, `\"` included.
    #[test]
    fn a_keyed_token_in_json_escaped_text_is_tagged() {
        let secret = token(ALNUM, 24);
        for text in [
            format!(r#"{{\"api_key\":\"{secret}\"}}"#),
            format!(r#"api_key={secret}\"}}"#),
            format!(r#"password={secret}\"}}"#),
        ] {
            assert_eq!(found(&text), one("generic-api-key", &secret), "{text}");
        }
    }

    /// `atlassian-api-token` holds the token end in each of its two branches, so each must take
    /// the JSON escape: the keyed one and the prefixed `ATATT3` one.
    #[test]
    fn an_atlassian_token_in_json_escaped_text_is_tagged() {
        let keyed = format!(
            "{}{}",
            token("0123456789abcdefghijklmnopqrstuvwxyz", 20),
            token("0123456789abcdef", 4)
        );
        let prefixed = format!("ATATT3{}", token(&format!("{ALNUM}_-="), 186));
        for (before, secret) in [
            (r#"{\"jira_api_token\":\""#, &keyed),
            (r#"{\"confluence_token\":\""#, &keyed),
            (r#"{\"note\":\""#, &prefixed),
        ] {
            let text = format!(r#"{before}{secret}\"}}"#);
            assert_eq!(found(&text), one("atlassian-api-token", secret), "{text}");
        }
    }

    /// Only a JSON escape ends a keyed value: a backslash before any other letter is part of a
    /// path or an identifier, as in plain text. A path's backslash before a JSON escape letter
    /// (`\temp`, `\users`) cannot be told from the escape, so it ends the value and the tag
    /// covers exactly the value before it.
    #[test]
    fn a_backslash_that_is_no_json_escape_does_not_end_a_keyed_value() {
        let secret = token(ALNUM, 24);
        assert_eq!(found(&format!(r"password={secret}\q")), []);
        assert_eq!(found(&format!(r#"password: "{secret}\x""#)), []);
        for text in [
            format!(r"password={secret}\temp"),
            format!(r"password={secret}\users"),
        ] {
            assert_eq!(found(&text), one("generic-api-key", &secret), "{text}");
        }
    }

    /// A token end that is a backslash must leave the next token its own start: two tokens of one
    /// rule, a prefixed one, a keyless one and one that ends on `\b`, apart by each separator.
    #[test]
    fn two_tokens_of_a_rule_apart_by_an_escape_are_both_tagged() {
        let reversed = |alphabet: &str| alphabet.chars().rev().collect::<String>();
        let anthropic = |alphabet: &str| format!("sk-ant-api03-{}AA", token(alphabet, 93));
        let npm = |alphabet: &str| format!("npm_{}", token(alphabet, 36));
        let easypost = |alphabet: &str| format!("EZAK{}", token(alphabet, 54));
        let anthropic_alphabet = format!("{ALNUM}_-");
        let tokens = [
            (
                "anthropic-api-key",
                anthropic(&anthropic_alphabet),
                anthropic(&reversed(&anthropic_alphabet)),
            ),
            ("npm-access-token", npm(ALNUM), npm(&reversed(ALNUM))),
            (
                "easypost-api-token",
                easypost(ALNUM),
                easypost(&reversed(ALNUM)),
            ),
        ];
        for (rule, first, second) in tokens {
            for separator in [" ", "\n", r"\n", r"\t", r"\r", r"\n\n", r#"\""#, r#"\"\""#] {
                assert_eq!(
                    found(&format!("{first}{separator}{second}")),
                    [
                        (rule.to_owned(), first.clone()),
                        (rule.to_owned(), second.clone())
                    ],
                    "{rule} {separator}"
                );
            }
        }
    }

    /// A rule without a capture group tags its whole match, which stays clear of the escape
    /// that let it start there.
    #[test]
    fn a_token_of_a_rule_without_a_group_after_an_escape_is_tagged_as_after_a_space() {
        let sentry_token = format!(
            "sntrys_eyJpYXQiO{}LCJyZWdpb25fdXJs{}_{}",
            token(ALNUM, 40),
            token(ALNUM, 40),
            token(ALNUM, 43)
        );
        let expected = one("sentry-org-token", &format!("{sentry_token} "));
        for before in [" ", r"\n", r"\r", r"\t"] {
            assert_eq!(
                found(&format!("x{before}{sentry_token} y")),
                expected,
                "{before}"
            );
        }
    }

    #[test]
    fn a_specific_rule_supersedes_the_generic_one() {
        let pat = github_pat();
        assert_eq!(
            found(&format!("api_key = \"{pat}\"")),
            one("github-pat", &pat)
        );
    }

    /// An `oauth` flag's `auth` reads as a key and the list's comma as its assignment, so
    /// upstream's generic rule takes the next flag for a secret. A dated name is a few short
    /// lowercase words, or short numbers with an optional unit, before the date; a token before
    /// one is still a secret.
    #[test]
    fn a_dated_name_is_no_secret() {
        let alnum = token(ALNUM, 24);
        let hex = format!("k{}", &SecretFingerprint::of(b"a key").to_string()[..32]);
        let letters = token("abcdefghijklmnopqrstuvwxyz", 24);
        let cases = [
            // A flag of the form `<word>-<word>-YYYY-MM-DD`, and a one-word flag.
            ("oauth-2025-04-20,zebra-quokka-2025-05-14", None),
            ("zebra-quokka-2025-05-14,oauth-2025-04-20", None),
            (
                "oauth-2025-04-20,fine-grained-tool-streaming-2025-05-14",
                None,
            ),
            // A word after the first may be a short number with an optional short unit.
            // Upstream's stopwords (`context`, `output`) clear the last two flags as well.
            ("oauth-2025-04-20,zebra-quokka-9k-2025-05-14", None),
            ("oauth-2025-04-20,zebra-12-2025-05-14", None),
            ("oauth-2025-04-20,context-1m-2025-08-07", None),
            ("oauth-2025-04-20,output-128k-2025-02-19", None),
            // A token, with or without a date after it.
            (&format!("oauth-2025-04-20,{alnum}"), Some(alnum)),
            (
                &format!("oauth-2025-04-20,{hex}-2025-01-01"),
                Some(format!("{hex}-2025-01-01")),
            ),
            (
                &format!("oauth-2025-04-20,{letters}-2025-01-01"),
                Some(format!("{letters}-2025-01-01")),
            ),
            (
                &format!("oauth-2025-04-20,zebra-{hex}-2025-01-01"),
                Some(format!("zebra-{hex}-2025-01-01")),
            ),
        ];
        for (flags, secret) in cases {
            let expected = secret.map_or_else(Vec::new, |secret| one("generic-api-key", &secret));
            assert_eq!(
                found(&format!("\"beta\": \"{flags}\"")),
                expected,
                "{flags}"
            );
        }
    }

    #[test]
    fn an_idempotency_key_is_no_secret() {
        let hex = SecretFingerprint::of(b"a request").to_string();
        let uuid = format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        );
        assert_eq!(found(&format!("\"idempotency-key\": \"{uuid}\"")), []);
        assert_eq!(found(&format!("idempotency_key={uuid}\n")), []);
        assert_eq!(
            found(&format!(r#"{{\"idempotency-key\": \"{uuid}\"}}"#)),
            []
        );
        assert_eq!(
            found(&format!("\"api-key\": \"{uuid}\"")),
            one("generic-api-key", &uuid)
        );
    }

    /// A git object id in a text that mentions Sourcegraph is no Sourcegraph token; one under a
    /// `sourcegraph` key, and a prefixed token anywhere, still are.
    #[test]
    fn a_bare_hex_string_is_a_sourcegraph_token_only_under_its_key() {
        // A digest's hex passes the rule's entropy threshold, where `token`'s repeats too soon.
        let hex = SecretFingerprint::of(b"a commit").to_string()[..40].to_owned();
        assert_eq!(
            found(&format!("searched sourcegraph, then checked out {hex}\n")),
            []
        );
        assert_eq!(
            found(&format!("sourcegraph: {hex}\n")),
            one("sourcegraph-access-token", &hex)
        );
        let prefixed = format!("sgp_{hex}");
        assert_eq!(
            found(&format!("{prefixed} and {hex}\n")),
            one("sourcegraph-access-token", &prefixed)
        );
    }

    /// A Claude OAuth token of `kind` (`oat` or `ort`): the prefix, a 93-character base64url
    /// body and `AA`.
    fn oauth_token(kind: &str) -> String {
        let body = format!("{}-_{}", token(ALNUM, 45), token(ALNUM, 46));
        assert!(
            body.contains(|c: char| c.is_ascii_uppercase()),
            "the body covers every base64url class"
        );
        format!("sk-ant-{kind}01-{body}AA")
    }

    fn has_oauth_token_tag(text: &str) -> bool {
        found(text)
            .iter()
            .any(|(rule, _)| rule == "anthropic-oauth-token")
    }

    /// A Claude OAuth token is tagged by its own rule wherever it appears whole, JSON-escaped as
    /// in a stored transcript too; upstream's generic rule finds one only after a key.
    #[test]
    fn a_claude_oauth_token_is_tagged_wherever_it_appears_whole() {
        for kind in ["oat", "ort"] {
            let oauth = oauth_token(kind);
            for text in [
                format!("it printed {oauth} to the log"),
                format!("{{\"accessToken\": \"{oauth}\"}}"),
                format!("{{\\\"accessToken\\\":\\\"{oauth}\\\"}}"),
                format!("Authorization: Bearer {oauth}\n"),
                format!("token = {oauth}\n"),
                format!("it printed\\n{oauth}\\n"),
                format!("tokens {oauth}, next"),
                format!("({oauth})"),
                format!("?token={oauth}&next=1"),
            ] {
                assert_eq!(
                    found(&text),
                    one("anthropic-oauth-token", &oauth),
                    "in {text:?}"
                );
            }
        }
    }

    #[test]
    fn a_claude_oauth_token_is_tagged_only_in_full() {
        let oauth = oauth_token("oat");
        assert!(has_oauth_token_tag(&oauth));
        for text in [
            "the prefix sk-ant-oat01- alone".to_owned(),
            format!("{}AA", &oauth[..oauth.len() - 3]),
            format!("{}AB", &oauth[..oauth.len() - 2]),
            format!("{oauth}x"),
            format!("{oauth}-"),
            format!("{oauth}_"),
        ] {
            assert!(!has_oauth_token_tag(&text), "in {text:?}");
        }
    }

    #[test]
    fn a_password_in_a_url_is_tagged() {
        let password = token(ALNUM, 12);
        for (before, after) in [
            (
                "DATABASE_URL=postgres://app:",
                "@db.example:5432/app?sslmode=require",
            ),
            ("git clone https://bot:", "@git.example/app.git"),
            (r#"{\"url\":\"redis://:"#, r#"@[::1]:6379\"}"#),
            ("amqp://app%40example:", "@/jobs"),
        ] {
            assert_eq!(
                found(&format!("{before}{password}{after}")),
                one("generic-url-password", &password),
                "{before}{after}"
            );
        }
        let encoded = format!("{password}%40%2F");
        assert_eq!(
            found(&format!("mysql://app:{encoded}@db/app")),
            one("generic-url-password", &encoded)
        );
        // A host is no image digest for starting like one.
        for host in ["sha256db", "sha256:5432"] {
            assert_eq!(
                found(&format!("postgres://app:{encoded}@{host}/app")),
                one("generic-url-password", &encoded),
                "{host}"
            );
        }
        // A token with a rule of its own is tagged by that rule alone.
        let pat = github_pat();
        assert_eq!(
            found(&format!("https://x-access-token:{pat}@github.com/a/b")),
            one("github-pat", &pat)
        );
    }

    #[test]
    fn a_url_without_a_password_of_its_own_is_no_secret() {
        for stand_in in [
            "password",
            "postgres",
            "myPassword",
            "your_API_key-123",
            "${DB_PASSWORD}",
            "$DB_PASSWORD",
            "$dbPassword",
            "$DB_PASS2",
            "{password}",
            "<pass>",
            "********",
        ] {
            assert_eq!(
                found(&format!("postgres://app:{stand_in}@db/app")),
                [],
                "{stand_in}"
            );
        }
        for text in [
            "git@github.com:org/repo.git",
            "ssh://git@github.com:2222/org/repo.git",
            "http://localhost:3000/@vite/client",
            "https://example.com:8443?mail=ada@example.com",
            "docker://alpine:3.20.1-r0b1@sha256:0a4eaa0eecf5",
            "docker://alpine:3.20.1-r0b1@sha512:0a4eaa0eecf5",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_key_is_tagged_by_its_prefix_alone() {
        let hex = token("0123456789abcdef", 64);
        let alnum = token(ALNUM, 48);
        for key in [
            format!("sk-or-v1-{hex}"),
            format!("sk-{}", &hex[..32]),
            format!("gsk_{alnum}"),
            format!("xai-{alnum}"),
            format!("tskey-auth-{}-{}", &alnum[..12], &alnum[12..]),
            format!("dckr_pat_{}", &alnum[..27]),
            format!("cfut_{alnum}"),
        ] {
            for (before, after) in [
                ("it printed ", " once"),
                (r#"{\"k\":\""#, r#"\"}"#),
                (r"a\n", r"\nb"),
            ] {
                assert_eq!(
                    found(&format!("{before}{key}{after}")),
                    one("generic-prefixed-key", &key),
                    "{before}{key}{after}"
                );
            }
        }
        for name in [
            "re_export_source_files_by_name",
            "sk-learn-compatible-estimators",
            "fw_update_handler_for_tests_2",
        ] {
            assert_eq!(found(name), [], "{name}");
        }
    }

    #[test]
    fn a_credential_is_tagged_by_its_place() {
        for (before, secret, after) in [
            ("Authorization: Bearer ", "s3cr3t-session", "\n"),
            (
                r#"{\"authorization\":\"Bearer "#,
                "s3cr3t-session",
                r#"\"}"#,
            ),
            ("authorization: basic ", "YWRhOmh1bnRlcjI=", "\n"),
            ("Authorization: Token ", "s3cr3t-session", "\n"),
            (r#""x-api-key": ""#, "s3cr3t-session1", r#"""#),
        ] {
            assert_eq!(
                found(&format!("{before}{secret}{after}")),
                one("generic-credential-position", secret),
                "{before}{secret}{after}"
            );
        }
        for (before, secret, after) in [
            ("mysql -u root -p", "hunter2", " app"),
            ("mysql -u root -p", "letmein", " app"),
            ("mysql -u root -p'", "hunter2", "' app"),
            (r#"mysql -u root -p""#, "hunter 2", r#"" app"#),
            ("mysqldump --all-databases -p", "hunter2", "\n"),
            ("sshpass -p ", "letmein", " ssh ada@db.example"),
            (r#"{\"command\":\"mysql -p"#, "hunter2", r#"\"}"#),
        ] {
            assert_eq!(
                found(&format!("{before}{secret}{after}")),
                one("generic-password-flag", secret),
                "{before}{secret}{after}"
            );
        }
        for text in [
            "send the Bearer token with it",
            "Basic authentication is off",
            "Authorization: Bearer $TOKEN",
            "Authorization: Bearer <token>",
            "mysql -u root -p app",
            r#"mysql -u root -p"$PASSWORD" app"#,
            "mysql -u root -p$PASSWORD app",
            "x-api-key: string",
            "Authorization: token is missing",
            "mkdir -p hunter2",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_short_value_is_tagged_by_its_keys_name() {
        for (before, secret, after) in [
            ("password=", "hunter2", "\n"),
            ("DB_PASSWORD: ", "Tr0ub4dor!3", "\n"),
            (r#"{"password": ""#, "p@ss/w0rd", r#""}"#),
            (r#"{\"client_secret\":\""#, "hunter2!", r#"\"}"#),
            ("export PGPASSWORD='", "hunter2", "' && psql"),
            ("docker login --password ", "hunter2", " registry.example"),
            ("GET /callback?access_token=", "abc123", "&state=1"),
        ] {
            assert_eq!(
                found(&format!("{before}{secret}{after}")),
                one("generic-password", secret),
                "{before}{secret}{after}"
            );
        }
        for text in [
            "password: String,",
            "token = session.nextToken;",
            "let secret = read_secret(path)?;",
            "secret: process.env.CLIENT_SECRET,",
            "password=$DB_PASSWORD",
            "password=${DB_PASSWORD}",
            "--password-stdin",
            "max_tokens: 4096",
            "token_count: 123456789",
            "a token bucket2 refills",
            r#""password": "changeMe""#,
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_password_given_whole_is_tagged_however_plain() {
        for (before, secret, after) in [
            (r#"{"password": ""#, "correcthorsebattery", r#""}"#),
            (r#"{\"password\":\""#, "letmein", r#"\"}"#),
            ("password = '", "swordfish", "'"),
            ("DB_PASSWORD=", "supersecret", "\n"),
            ("PGPASSWORD=", "letmein", " psql"),
            (r"ran\nMYSQL_PASSWORD=", "letmein", r"\nb"),
            ("password=", "12345678", "\n"),
            ("spring.datasource.password=", "letmein", "\n"),
            ("GET /login?password=", "swordfish", "&next=/"),
            (r#"password=""#, "hunter2[1]xyz9", r#"""#),
            (r#"password=""#, "my pass w0rd99", r#"""#),
        ] {
            assert_eq!(
                found(&format!("{before}{secret}{after}")),
                one("generic-password-literal", secret),
                "{before}{secret}{after}"
            );
        }
        for (before, secret) in [("password=", "abc12"), ("pwd=", "a1b2c")] {
            assert_eq!(
                found(&format!("{before}{secret}\n")),
                one("generic-password", secret),
                "{before}{secret}"
            );
        }
        // The generic rule ends at the `&`, and the two mask as one.
        assert!(found("password='hunter2&more9'").contains(&(
            "generic-password-literal".to_owned(),
            "hunter2&more9".to_owned()
        )));
        for text in [
            r#""password": "string""#,
            r#""password": "Password""#,
            &format!("password: \"{}\",", "Type it again"),
            r#""password": "auth.login.password""#,
            r#""password": "current-password""#,
            r#"password = "{{ vault_password }}""#,
            r#"password: "${DB_PASSWORD}""#,
            "DB_PASSWORD=$(pass show db)",
            "DB_PASSWORD=$PASSWORD",
            "DB_PASSWORD=<password>",
            "connect(password=password)",
            "password=user.password",
            "connect(user=user, password=creds, port=5432)",
            "grant_type=password&scope=all",
            "fn set(password: u128)",
            "token: 4096",
            r#""output_cost_per_token": 2.5e-06,"#,
            "pwd: ~/notes2",
        ] {
            assert_eq!(found(text), [], "{text}");
        }
    }

    #[test]
    fn a_host_secret_is_found_in_any_shape_over_a_generic_match() {
        let password = token(ALNUM, 32);
        let collector = token("0123456789abcdef", 64);
        let policy = Policy::local_on_host(&[&password, &collector, ""], &[]);
        let found = |text: &str| -> Vec<(String, String)> {
            policy
                .scan(text.as_bytes())
                .into_iter()
                .map(|m| (m.rule.to_string(), text[m.span].to_owned()))
                .collect()
        };
        assert_eq!(
            found(&format!("{password}{collector}")),
            [
                (HOST_SECRET.to_owned(), password.clone()),
                (HOST_SECRET.to_owned(), collector)
            ]
        );
        assert_eq!(
            found(&format!("password = \"{password}\"")),
            one(HOST_SECRET, &password)
        );
        assert_eq!(found("no secret here"), []);
        assert!(!format!("{policy:?}").contains(&password));

        let policy = Policy::local_on_host(&[r#"a "b" \c"#], &[]);
        for (text, secret) in [
            (r#"a "b" \c"#, r#"a "b" \c"#),
            (r#"{"note":"a \"b\" \\c"}"#, r#"a \"b\" \\c"#),
        ] {
            let [hit] = &policy.scan(text.as_bytes())[..] else {
                panic!("{text} holds one secret");
            };
            assert_eq!((&*hit.rule, &text[hit.span.clone()]), (HOST_SECRET, secret));
        }
    }

    #[test]
    fn a_fingerprint_is_the_values_sha256_in_lowercase_hex() {
        let fingerprint = SecretFingerprint::of(b"abc");
        let spelled = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(fingerprint.to_string(), spelled);
        assert_eq!(spelled.parse::<SecretFingerprint>().ok(), Some(fingerprint));
        for broken in [
            &spelled[1..],
            &spelled.to_uppercase(),
            &format!("{}g", &spelled[1..]),
        ] {
            assert!(broken.parse::<SecretFingerprint>().is_err(), "{broken}");
        }
    }

    /// A value config ignores takes no tag from any scan, and [`Policy::scan_values`] names it
    /// suppressed; a value one character away is still tagged.
    #[test]
    fn a_value_config_ignores_is_suppressed_and_not_tagged() {
        let (ignored, kept) = (token(ALNUM, 24), token(ALNUM, 25));
        let policy = Policy::local_on_host(&[], &[SecretFingerprint::of(ignored.as_bytes())]);
        let text = format!("password = \"{ignored}\"\napi_key = \"{kept}\"");
        let at = |value: &str| {
            let start = text.find(value).expect("the text holds the value");
            SecretMatch {
                rule: "generic-api-key".into(),
                span: start..start + value.len(),
            }
        };
        assert_eq!(policy.scan(text.as_bytes()), [at(&kept)]);
        assert_eq!(
            policy.scan_values(text.as_bytes()),
            ValueScan {
                tagged: vec![(at(&kept), SecretFingerprint::of(kept.as_bytes()))],
                suppressed: vec![at(&ignored)],
            }
        );
    }

    #[test]
    fn a_generic_secret_that_runs_past_a_specific_one_is_kept() {
        let pat = github_pat();
        let longer = format!("{pat}{}", token(ALNUM, 8));
        assert_eq!(
            found(&format!("api_key = \"{longer}\"")),
            [
                ("github-pat".to_owned(), pat),
                ("generic-api-key".to_owned(), longer)
            ]
        );
    }

    #[test]
    fn matches_are_in_byte_order() {
        let rules =
            |text: &str| -> Vec<String> { found(text).into_iter().map(|(rule, _)| rule).collect() };
        let (pat, aws) = (github_pat(), format!("AKIA{}", token(BASE32, 16)));
        assert_eq!(
            rules(&format!("{aws} then {pat}")),
            ["aws-access-token", "github-pat"]
        );
        let generic = format!("password = \"{}\"", token(ALNUM, 24));
        assert_eq!(
            rules(&format!("{generic} {pat}")),
            ["generic-api-key", "github-pat"]
        );
    }

    /// A rule without a secret group tags its first non-empty group, as gitleaks does
    /// (`detect/detect.go:531-536` at v8.30.1), even when that group is part of the structure.
    #[test]
    fn a_rule_without_a_secret_group_tags_its_first_group() {
        let hex = token("0123456789abcdef", 64);
        let uuid = |offset: usize| {
            let t = &hex[offset..];
            format!(
                "{}-{}-{}-{}-{}",
                &t[..8],
                &t[8..12],
                &t[12..16],
                &t[16..20],
                &t[20..32]
            )
        };
        let prefix = "https://tenant.webhook.office.com/webhookb2/";
        let text = format!(
            "{prefix}{}@{}/IncomingWebhook/{}/{}",
            uuid(0),
            uuid(1),
            &hex[..32],
            uuid(2)
        );
        // `([a-z0-9]{4}-){3}` captures its last repetition: the first UUID's fourth part and dash.
        let start = prefix.len() + 19;
        assert_eq!(
            LOCAL.scan(text.as_bytes()),
            [SecretMatch {
                rule: "microsoft-teams-webhook".into(),
                span: start..start + 5,
            }]
        );
    }

    /// A rule's last class can stop one byte into a multi-byte character, where Go's regexp
    /// takes the whole character; the span still ends on a character boundary.
    #[test]
    fn a_span_ends_on_a_character_boundary() {
        let org = format!(
            "sntrys_eyJpYXQiO{}LCJyZWdpb25fdXJs{}_{}",
            token(ALNUM, 24),
            token(ALNUM, 24),
            token(ALNUM, 43)
        );
        let text = format!("{org}é");
        let matches = LOCAL.scan(text.as_bytes());
        assert_eq!(
            matches,
            [SecretMatch {
                rule: "sentry-org-token".into(),
                span: 0..text.len(),
            }]
        );
    }

    #[test]
    fn no_secret_value_appears_in_a_tag_or_a_debug_print() {
        let pat = github_pat();
        let text = format!("token: {pat}");
        let matches = LOCAL.scan(text.as_bytes());
        assert_eq!(matches.len(), 1);
        for (index, m) in matches.iter().enumerate() {
            let (key, value) = m.to_attribute(TaggedField::Body, index);
            for printed in [key, value, format!("{m:?}"), format!("{:?}", *LOCAL)] {
                assert!(!printed.contains(&pat), "{printed}");
            }
        }
    }

    #[test]
    fn the_tag_spells_rule_span_and_field() {
        let m = SecretMatch {
            rule: "github-pat".into(),
            span: 12..52,
        };
        assert_eq!(
            m.to_attribute(TaggedField::Attribute("gen_ai.prompt"), 3),
            (
                "scry.secret.3".to_owned(),
                "github-pat 12..52 gen_ai.prompt".to_owned()
            )
        );
    }

    #[test]
    fn a_tag_parses_back_to_its_match_and_field() {
        let m = SecretMatch {
            rule: "github-pat".into(),
            span: 12..52,
        };
        // A field may hold spaces: it is everything after the second one.
        let field = TaggedField::Attribute("a key with spaces");
        let (_, value) = m.to_attribute(field, 0);
        assert_eq!(
            SecretMatch::from_attribute(&value),
            Some(SecretTag {
                secret_match: m.clone(),
                field
            })
        );
        // An attribute keyed `Body` is spelled as a log's body is.
        let (_, value) = m.to_attribute(TaggedField::Attribute("Body"), 0);
        assert_eq!(
            SecretMatch::from_attribute(&value).map(|tag| tag.field),
            Some(TaggedField::Body)
        );
        for broken in [
            "",
            "github-pat",
            "github-pat 12..52",
            "github-pat 12-52 Body",
            "github-pat 52..12 Body",
            "github-pat x..52 Body",
            " 12..52 Body",
        ] {
            assert_eq!(SecretMatch::from_attribute(broken), None, "{broken:?}");
        }
    }

    /// One 8 MiB line dense with secrets: every generic finding tests its line and is checked
    /// against the specific findings, which must stay linear in the record's length.
    #[test]
    fn an_8_mib_line_dense_with_secrets_scans_in_bounded_time() {
        let pair = format!(
            "api_key = \"{}\" password: {} ",
            github_pat(),
            token(ALNUM, 24)
        );
        let record = pair.repeat(8 * 1024 * 1024 / pair.len() + 1);
        // Compile the rules first, so the bound times only the scan.
        let policy = LazyLock::force(&LOCAL);

        #[expect(clippy::disallowed_methods, reason = "the test times the scan")]
        let start = Instant::now();
        let matches = policy.scan(record.as_bytes());
        let elapsed = start.elapsed();
        assert_eq!(matches.len(), 2 * record.matches("api_key").count());
        // About 1 s in a release build and 5 to 8 s in a dev one; a quadratic scan takes minutes.
        assert!(elapsed < Duration::from_secs(60), "{elapsed:?}");
    }

    fn text() -> impl Strategy<Value = Vec<u8>> {
        prop_oneof![
            proptest::collection::vec(any::<u8>(), 0..2048),
            proptest::string::bytes_regex(
                "(?s-u)((ghp_|AKIA|xoxb-|sk_live_|api_key = \"|password: |sonar_token=|\n)[A-Za-z0-9_=\"' -]{0,60}){0,20}"
            )
            .expect("a valid pattern"),
        ]
    }

    /// A field a tag can name, other than an attribute keyed as the body is spelled.
    fn field() -> impl Strategy<Value = Option<String>> {
        prop_oneof![
            Just(None),
            ".+".prop_filter("not the body's spelling", |key| key != "Body")
                .prop_map(Some),
        ]
    }

    proptest! {
        #[test]
        fn a_tag_never_panics_on_any_text(value in ".*") {
            let _ = SecretMatch::from_attribute(&value);
        }

        #[test]
        fn a_tag_parses_back_to_the_match_and_field_it_spells(
            rule in "[^ ]+",
            start in 0..usize::MAX - 1,
            length in 1..1_000_usize,
            key in field(),
            index in any::<usize>(),
        ) {
            let secret_match = SecretMatch {
                rule: rule.into(),
                span: start..start.saturating_add(length),
            };
            let field = key.as_deref().map_or(TaggedField::Body, TaggedField::Attribute);
            let (_, value) = secret_match.to_attribute(field, index);
            prop_assert_eq!(
                SecretMatch::from_attribute(&value),
                Some(SecretTag { secret_match, field })
            );
        }

        #[test]
        fn a_fingerprint_never_panics_on_any_text(text in ".*|[0-9a-fA-Fg]{64}") {
            let _ = text.parse::<SecretFingerprint>();
        }

        #[test]
        fn a_fingerprint_parses_back_from_its_spelling(
            value in proptest::collection::vec(any::<u8>(), 0..256),
        ) {
            let fingerprint = SecretFingerprint::of(&value);
            prop_assert_eq!(
                fingerprint.to_string().parse::<SecretFingerprint>().ok(),
                Some(fingerprint)
            );
        }

        #[test]
        fn scanning_never_alters_the_text_and_spans_stay_inside_it(text in text()) {
            let before = text.clone();
            let matches = LOCAL.scan(&text);
            prop_assert_eq!(&text, &before);
            for m in &matches {
                prop_assert!(m.span.start <= m.span.end && m.span.end <= text.len());
            }
            prop_assert!(matches.is_sorted_by_key(|m| (m.span.start, m.span.end)));
        }
    }
}
