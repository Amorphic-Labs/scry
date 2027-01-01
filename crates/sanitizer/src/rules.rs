//! gitleaks' rules with scry's changes, compiled once and scanned with gitleaks' semantics
//! (`detect/detect.go` at v8.30.1): a keyword prefilter, every match of each hit rule, the secret
//! group, the entropy threshold, global then per-rule allowlists, and generic-rule
//! de-duplication. Path rules, commit and path allowlists, decoding and multi-part rules don't
//! apply to a text field.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::ops::Range;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use regex::bytes::{Regex, RegexBuilder};
use serde::Deserialize;
use serde::de::IgnoredAny;

use crate::SecretMatch;

const GITLEAKS_TOML: &str = include_str!("../rules/gitleaks.toml");
const SCRY_TOML: &str = include_str!("../rules/scry.toml");

/// gitleaks' token end: a quote, a backtick, whitespace, `;`, an escaped newline or the end.
const TOKEN_END: &str = r#"(?:[\x60'"\s;]|\\[nr]|$)"#;
/// [`TOKEN_END`] with every JSON escape: `\"`, `\\`, `\/`, `\b`, `\f`, `\n`, `\r`, `\t` and `\u`.
const JSON_TOKEN_END: &str = r#"(?:[\x60'"\s;]|\\["\\/bfnrtu]|$)"#;
/// The letters of the JSON escapes that may stand where a token starts: `\n`, `\r` and `\t`.
const START_ESCAPES: &str = "nrt";
/// A JSON escape's width: its backslash and its letter.
const ESCAPE_WIDTH: usize = 2;
/// gitleaks' quotes and spaces between a keyed rule's key and its separator.
const KEY_QUOTES: &str = r#"[\s'"]{0,3}"#;
/// The same, with JSON's escaped quote too.
const JSON_KEY_QUOTES: &str = r#"(?:[\s'"]|\\"){0,3}"#;
/// gitleaks' quotes, spaces and `=` between a keyed rule's separator and its value.
const VALUE_QUOTES: &str = r#"[\x60'"\s=]{0,5}"#;
/// The same, with JSON's escaped quote too.
const JSON_VALUE_QUOTES: &str = r#"(?:[\x60'"\s=]|\\"){0,5}"#;

/// The rule that tags the host's own secrets.
pub const HOST_SECRET: &str = "host-secret";

/// The rule file's shape. Unknown fields fail the load, so a newer rule file that needs a
/// feature this port lacks fails the compile test instead of matching differently.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RuleFile {
    #[serde(rename = "title")]
    _title: IgnoredAny,
    #[serde(rename = "minVersion")]
    _min_version: IgnoredAny,
    allowlist: AllowlistSpec,
    rules: Vec<RuleSpec>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RuleSpec {
    id: String,
    #[serde(rename = "description")]
    _description: IgnoredAny,
    regex: Option<String>,
    path: Option<String>,
    #[serde(default)]
    keywords: Vec<String>,
    entropy: Option<f64>,
    secret_group: Option<usize>,
    #[serde(default)]
    allowlists: Vec<AllowlistSpec>,
    /// Whether [`Self::allow_json_escapes`] let the regex start after a [`START_ESCAPES`] escape.
    #[serde(skip)]
    can_start_after_escape: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct AllowlistSpec {
    #[serde(rename = "description")]
    _description: Option<IgnoredAny>,
    #[serde(default)]
    condition: Condition,
    #[serde(default)]
    regex_target: Target,
    #[serde(default)]
    regexes: Vec<String>,
    #[serde(default)]
    stopwords: Vec<String>,
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    commits: Vec<String>,
}

/// Whether an allowlist needs any one of its checks or all of them.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
enum Condition {
    #[default]
    Or,
    And,
}

/// What an allowlist's regexes test.
#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Target {
    #[default]
    Secret,
    Match,
    Line,
}

impl RuleFile {
    fn vendored() -> Self {
        toml::from_str(GITLEAKS_TOML).expect("the vendored gitleaks rules parse")
    }
}

/// The file of scry's changes to the vendored rules and its added rules (`rules/scry.toml`).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChangeFile {
    #[serde(default)]
    rules: Vec<RuleChange>,
    /// Rules gitleaks lacks, in the vendored file's own schema.
    #[serde(default)]
    added: Vec<RuleSpec>,
}

/// One rule's change: a regex in place of its own, allowlists added to its own, or both.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleChange {
    id: String,
    regex: Option<RegexChange>,
    #[serde(default)]
    allowlists: Vec<AllowlistSpec>,
}

/// A regex in place of a rule's own, and the vendored regex it was written against.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegexChange {
    replaces: String,
    with: String,
}

impl ChangeFile {
    fn scry() -> Self {
        toml::from_str(SCRY_TOML).expect("scry's rule changes parse")
    }

    /// Applies each change to the rule of its id in `specs`, then appends the added rules.
    /// Panics on a change that changes nothing, names no text rule, or replaces a regex other
    /// than the rule's, and on an added rule whose id a gitleaks text rule has, as after a
    /// re-vendoring that changed or added one: the rules are part of the binary, so the compile
    /// test catches each.
    fn apply(self, specs: &mut Vec<RuleSpec>) {
        for change in self.rules {
            let RuleChange {
                id,
                regex,
                allowlists,
            } = change;
            assert!(
                regex.is_some() || !allowlists.is_empty(),
                "scry.toml's change to {id} changes nothing"
            );
            let spec = specs
                .iter_mut()
                .find(|spec| spec.id == id)
                .unwrap_or_else(|| panic!("scry.toml changes {id}, a gitleaks text rule"));
            if let Some(RegexChange { replaces, with }) = regex {
                assert!(
                    spec.regex.as_ref() == Some(&replaces),
                    "scry.toml replaces a regex of {id} that the vendored rule no longer has"
                );
                spec.regex = Some(with);
            }
            spec.allowlists.extend(allowlists);
        }
        for added in self.added {
            assert!(
                specs.iter().all(|spec| spec.id != added.id),
                "scry.toml adds {}, a gitleaks text rule",
                added.id
            );
            specs.push(added);
        }
    }
}

impl RuleSpec {
    /// Lets every copy of the regex's token end, its leading `\b` and its keyed quote runs take
    /// JSON's escapes, since a tool result reaches the sanitizer as raw's JSON text, a quote in it `\"`
    /// and a newline `\n`. No alternative it adds has a capture group, so the secret group stays
    /// the token.
    fn allow_json_escapes(&mut self) {
        let Some(regex) = &mut self.regex else {
            return;
        };

        // The token end: a JSON escape's backslash ends a token as a quote does. A rule with
        // two branches holds it twice.
        *regex = regex.replace(TOKEN_END, JSON_TOKEN_END);

        // The start: a token after a literal `\n` has no `\b` before it, for `n` is a word
        // character too.
        let flags = if regex.starts_with("(?i)") {
            "(?i)"
        } else {
            ""
        };
        if let Some(rest) = regex[flags.len()..].strip_prefix(r"\b") {
            *regex = format!(r"{flags}(?:\b|\\[{START_ESCAPES}]){rest}");
            self.can_start_after_escape = true;
        }

        // The keyed quote runs: a quote in JSON text is `\"`.
        *regex = regex
            .replace(KEY_QUOTES, JSON_KEY_QUOTES)
            .replace(VALUE_QUOTES, JSON_VALUE_QUOTES);
    }

    /// A text field has no path, so a rule that also needs one never matches it.
    const fn scans_text(&self) -> bool {
        self.path.is_none()
    }

    /// The rule that tags each of `secrets` wherever it appears, whatever its shape, and as JSON
    /// text escapes it; `None` without one. Each is its own keyword and a literal of the regex,
    /// longest first so the longest of two that start alike wins.
    fn host_secret(secrets: &[&str]) -> Option<Self> {
        let mut secrets: Vec<String> = secrets
            .iter()
            .filter(|secret| !secret.is_empty())
            .flat_map(|secret| {
                let quoted = serde_json::Value::from(*secret).to_string();
                [(*secret).to_owned(), quoted[1..quoted.len() - 1].to_owned()]
            })
            .collect();
        if secrets.is_empty() {
            return None;
        }
        secrets.sort_by(|a, b| b.len().cmp(&a.len()).then_with(|| a.cmp(b)));
        secrets.dedup();
        let literals: Vec<String> = secrets.iter().map(|secret| regex::escape(secret)).collect();
        Some(Self {
            id: HOST_SECRET.to_owned(),
            _description: IgnoredAny,
            regex: Some(literals.join("|")),
            path: None,
            keywords: secrets,
            entropy: None,
            secret_group: None,
            allowlists: Vec::new(),
            can_start_after_escape: false,
        })
    }
}

/// The compiled rule set.
pub(crate) struct RuleSet {
    rules: Box<[Rule]>,
    /// One pattern per distinct lowercase keyword.
    keywords: AhoCorasick,
    /// For each keyword pattern, the rules that list it.
    keyword_rules: Box<[Box<[usize]>]>,
    global: Allowlist,
}

struct Rule {
    id: Box<str>,
    regex: Regex,
    secret_group: Option<usize>,
    /// Whether the regex may start on a [`START_ESCAPES`] escape.
    can_start_after_escape: bool,
    entropy: Option<f64>,
    allowlists: Box<[Allowlist]>,
    /// gitleaks drops a generic rule's finding that a specific rule also found.
    is_generic: bool,
}

struct Allowlist {
    condition: Condition,
    target: Target,
    regexes: Box<[Regex]>,
    stopwords: Option<AhoCorasick>,
}

/// One finding before de-duplication: the rule and the secret.
struct Finding {
    rule_index: usize,
    span: Range<usize>,
}

impl RuleSet {
    /// The vendored gitleaks rules with scry's changes, and a rule for the host's own
    /// `secrets`. The rules are part of the binary, so one that fails to load is a build defect
    /// the compile test catches, not an input error.
    pub(crate) fn local(secrets: &[&str]) -> Self {
        let file = RuleFile::vendored();
        let mut specs: Vec<RuleSpec> = file
            .rules
            .into_iter()
            .filter(RuleSpec::scans_text)
            .collect();
        ChangeFile::scry().apply(&mut specs);
        for spec in &mut specs {
            spec.allow_json_escapes();
        }
        specs.extend(RuleSpec::host_secret(secrets));

        let mut rules_by_keyword: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (rule_index, spec) in specs.iter().enumerate() {
            for keyword in &spec.keywords {
                rules_by_keyword
                    .entry(keyword.to_ascii_lowercase())
                    .or_default()
                    .push(rule_index);
            }
        }

        Self {
            rules: specs.into_iter().map(Rule::new).collect(),
            keywords: case_insensitive(rules_by_keyword.keys()),
            keyword_rules: rules_by_keyword
                .into_values()
                .map(Vec::into_boxed_slice)
                .collect(),
            global: Allowlist::new(file.allowlist, "global")
                .expect("the global allowlist checks more than paths"),
        }
    }

    /// The secrets in `text`, sorted by position then rule id.
    pub(crate) fn scan(&self, text: &[u8]) -> Vec<SecretMatch> {
        // Run only the rules whose keywords appear, as gitleaks does.
        let mut keywords = self.keywords.find_overlapping_iter(text).peekable();
        if keywords.peek().is_none() {
            return Vec::new();
        }
        let mut is_hit_by_rule = vec![false; self.rules.len()];
        for keyword in keywords {
            for &rule_index in &self.keyword_rules[keyword.pattern().as_usize()] {
                is_hit_by_rule[rule_index] = true;
            }
        }
        let findings = is_hit_by_rule
            .iter()
            .enumerate()
            .filter(|&(_, &is_hit)| is_hit)
            .flat_map(|(rule_index, _)| {
                self.rules[rule_index].findings(rule_index, text, &self.global)
            });

        let mut matches: Vec<SecretMatch> = self
            .without_superseded(findings)
            .map(|finding| SecretMatch {
                // A SecretMatch owns its rule id, so each match copies the short id.
                rule: self.rules[finding.rule_index].id.clone(),
                span: finding.span,
            })
            .collect();
        matches.sort_by(|a, b| {
            (a.span.start, a.span.end, &a.rule).cmp(&(b.span.start, b.span.end, &b.rule))
        });
        matches
    }

    /// `findings` without each generic finding whose secret lies inside a specific rule's
    /// secret, or is the secret of a generic rule before its own.
    fn without_superseded(
        &self,
        findings: impl IntoIterator<Item = Finding>,
    ) -> impl Iterator<Item = Finding> {
        let (generic, mut specific): (Vec<Finding>, Vec<Finding>) = findings
            .into_iter()
            .partition(|finding| self.rules[finding.rule_index].is_generic);
        // gitleaks compares the secrets' text on one line (`detect/utils.go:141`); a specific
        // rule finds every copy of its secret, so comparing positions drops the same findings
        // with one sort instead of comparing every pair.
        specific.sort_by_key(|finding| finding.span.start);
        // The furthest end among the specific secrets that start at or before each one.
        let reach: Vec<usize> = specific
            .iter()
            .scan(0, |end, finding| {
                *end = finding.span.end.max(*end);
                Some(*end)
            })
            .collect();
        let mut generic_spans = HashSet::new();
        let kept: Vec<Finding> = generic
            .into_iter()
            .filter(|finding| {
                let before = specific.partition_point(|s| s.span.start <= finding.span.start);
                before == 0 || reach[before - 1] < finding.span.end
            })
            .filter(|finding| generic_spans.insert(finding.span.clone()))
            .collect();
        specific.into_iter().chain(kept)
    }
}

impl fmt::Debug for RuleSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuleSet")
            .field("rules", &self.rules.len())
            .finish_non_exhaustive()
    }
}

impl Rule {
    fn new(spec: RuleSpec) -> Self {
        let RuleSpec {
            id,
            _description,
            regex: pattern,
            path: _,
            keywords: _,
            entropy,
            secret_group,
            allowlists,
            can_start_after_escape,
        } = spec;
        let pattern = pattern.unwrap_or_else(|| panic!("gitleaks rule {id} has a regex or a path"));
        Self {
            can_start_after_escape,
            regex: compile(&pattern).unwrap_or_else(|e| panic!("gitleaks rule {id} compiles: {e}")),
            secret_group,
            entropy,
            allowlists: allowlists
                .into_iter()
                .filter_map(|allowlist| Allowlist::new(allowlist, &id))
                .collect(),
            is_generic: id.to_lowercase().contains("generic"),
            id: id.into(),
        }
    }

    /// This rule's findings in `text` that pass its entropy threshold and both allowlists.
    fn findings(&self, rule_index: usize, text: &[u8], global: &Allowlist) -> Vec<Finding> {
        let mut findings = Vec::new();
        let mut from = 0;
        while from <= text.len() {
            let Some(captures) = self.regex.captures_at(text, from) else {
                break;
            };
            let whole = captures.get(0).expect("group 0 is the whole match");
            // The secret is the secret group, else the first non-empty group. A rule with
            // neither has the match for its secret.
            let secret = match self.secret_group {
                Some(group) => captures.get(group),
                None => captures.iter().skip(1).flatten().find(|g| !g.is_empty()),
            };
            // The next match may start where this secret ends, not where the match does: a
            // token end that is a backslash is the start of the next token's `\n`.
            from = secret
                .map_or(whole.end(), |secret| secret.end())
                .max(whole.start() + 1);
            // A keyed rule whose group took no part in the match has no secret to tag.
            if self.secret_group.is_some() && secret.is_none() {
                continue;
            }
            findings.extend(self.finding(
                rule_index,
                text,
                global,
                whole.range(),
                secret.map(|secret| secret.range()),
            ));
        }
        findings
    }

    /// The finding of one match, `None` when it fails the entropy threshold or an allowlist.
    /// `secret` is the span of the rule's secret, the match when it has none.
    fn finding(
        &self,
        rule_index: usize,
        text: &[u8],
        global: &Allowlist,
        whole: Range<usize>,
        secret: Option<Range<usize>>,
    ) -> Option<Finding> {
        let matched = trim_newlines(text, whole);
        let span = secret.unwrap_or_else(|| {
            // The escape that let the match start there is no part of the token.
            let starts_on_escape = self.can_start_after_escape
                && matches!(
                    text[matched.start..].get(..ESCAPE_WIDTH),
                    Some([b'\\', letter]) if START_ESCAPES.as_bytes().contains(letter)
                );
            let start = if starts_on_escape {
                matched.start + ESCAPE_WIDTH
            } else {
                matched.start
            };
            start..matched.end
        });
        let span = to_char_end(text, span);

        if self
            .entropy
            .is_some_and(|threshold| shannon_entropy(&text[span.clone()]) <= threshold)
        {
            return None;
        }
        let line = line_around(text, &matched);
        let candidate = Candidate {
            secret: &text[span.clone()],
            matched: &text[matched],
            line: &text[line],
        };
        if global.allows(&candidate) || self.allowlists.iter().any(|a| a.allows(&candidate)) {
            return None;
        }
        Some(Finding { rule_index, span })
    }
}

/// The three texts an allowlist can test.
struct Candidate<'a> {
    secret: &'a [u8],
    matched: &'a [u8],
    line: &'a [u8],
}

impl Allowlist {
    /// `None` for an allowlist that can never apply to a text field: one that needs a path or a
    /// commit to match too (condition AND), or checks nothing but paths and commits.
    fn new(spec: AllowlistSpec, rule_id: &str) -> Option<Self> {
        let AllowlistSpec {
            _description,
            condition,
            regex_target,
            regexes: patterns,
            stopwords,
            paths,
            commits,
        } = spec;
        let needs_location = !paths.is_empty() || !commits.is_empty();
        if matches!(condition, Condition::And) && needs_location {
            return None;
        }
        if patterns.is_empty() && stopwords.is_empty() {
            return None;
        }
        let stopwords: Vec<String> = stopwords.iter().map(|word| word.to_lowercase()).collect();
        Some(Self {
            condition,
            target: regex_target,
            regexes: patterns
                .iter()
                .map(|pattern| {
                    compile(pattern).unwrap_or_else(|e| {
                        panic!("gitleaks allowlist regex of {rule_id} compiles: {e}")
                    })
                })
                .collect(),
            stopwords: (!stopwords.is_empty()).then(|| case_insensitive(&stopwords)),
        })
    }

    /// Whether this allowlist clears the finding (`detect/detect.go:823-891`).
    fn allows(&self, candidate: &Candidate<'_>) -> bool {
        let target = match self.target {
            Target::Secret => candidate.secret,
            Target::Match => candidate.matched,
            Target::Line => candidate.line,
        };
        let has_regex_match = !target.is_empty() && self.regexes.iter().any(|r| r.is_match(target));
        let has_stopword = !candidate.secret.is_empty()
            && self
                .stopwords
                .as_ref()
                .is_some_and(|words| words.is_match(candidate.secret));
        match self.condition {
            Condition::Or => has_regex_match || has_stopword,
            Condition::And => {
                (self.regexes.is_empty() || has_regex_match)
                    && (self.stopwords.is_none() || has_stopword)
            }
        }
    }
}

/// Compile a gitleaks (Go) pattern, ASCII-only as Go's `\d`, `\s`, `\w` and `\b` are.
fn compile(pattern: &str) -> Result<Regex, regex::Error> {
    RegexBuilder::new(&escape_literal_braces(pattern))
        // Unicode off also keeps every rule under regex's default size limit.
        .unicode(false)
        .build()
}

/// `pattern` with each `{` that starts no repetition escaped: Go reads `{{` as literal text,
/// where Rust's regex rejects it.
fn escape_literal_braces(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            // Escapes are copied whole; in a class, `\{` and `{` are alike.
            '\\' => {
                out.push(c);
                out.extend(chars.next().map(|(_, escaped)| escaped));
            }
            '{' if !starts_repetition(&pattern[i + 1..]) => out.push_str("\\{"),
            _ => out.push(c),
        }
    }
    out
}

/// Whether `rest`, the text after a `{`, is a repetition: `n}`, `n,}` or `n,m}`.
fn starts_repetition(rest: &str) -> bool {
    let Some((body, _)) = rest.split_once('}') else {
        return false;
    };
    let (min, max) = body.split_once(',').unwrap_or((body, "0"));
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    !min.is_empty() && digits(min) && digits(max)
}

/// One automaton finding any of `words` as a case-insensitive substring, overlapping.
fn case_insensitive<'a>(words: impl IntoIterator<Item = &'a String>) -> AhoCorasick {
    AhoCorasickBuilder::new()
        .ascii_case_insensitive(true)
        .build(words)
        .expect("a few thousand short words fit the automaton")
}

/// `range` without leading or trailing newlines, as gitleaks trims a match.
fn trim_newlines(text: &[u8], range: Range<usize>) -> Range<usize> {
    let slice = &text[range.clone()];
    let start = slice.iter().take_while(|b| **b == b'\n').count();
    let end = slice[start..]
        .iter()
        .rev()
        .take_while(|b| **b == b'\n')
        .count();
    range.start + start..range.end - end
}

/// `range` run on to the end of a valid multi-byte character its last byte starts or continues;
/// each byte of invalid UTF-8 stays one character.
fn to_char_end(text: &[u8], range: Range<usize>) -> Range<usize> {
    // With Unicode off, a negated class consumes one byte of a multi-byte character, where Go's
    // regexp consumes all of it; Go reads each byte of invalid UTF-8 as one character.
    let floor = range.end.saturating_sub(4).max(range.start);
    let Some(lead) = (floor..range.end).rev().find(|&i| text[i] & 0xC0 != 0x80) else {
        return range;
    };
    let char_len = text[lead..text.len().min(lead + 4)]
        .utf8_chunks()
        .next()
        .and_then(|chunk| chunk.valid().chars().next())
        .map_or(0, char::len_utf8);
    range.start..range.end.max(lead + char_len)
}

/// Bytes searched on each side of a match for its line's ends. A record is often one long
/// line, and every generic finding tests its line, so an unbounded line makes a scan quadratic.
const LINE_WINDOW: usize = 1024;

/// The line `range` sits on, at most [`LINE_WINDOW`] bytes past either end. A line ends at a
/// newline or at an escaped one (`\n`, `\r`), as in a JSON string; gitleaks' patterns end a
/// secret at either too, and may consume the escaped one.
fn line_around(text: &[u8], range: &Range<usize>) -> Range<usize> {
    let floor = range.start.saturating_sub(LINE_WINDOW);
    let ceiling = range.end.saturating_add(LINE_WINDOW).min(text.len());
    let start = (floor..range.start)
        .rev()
        .find_map(|i| line_end_len(text, i).map(|len| (i + len).min(range.start)))
        .unwrap_or(floor);
    let end = (range.end.saturating_sub(2).max(range.start)..ceiling)
        .find(|&i| line_end_len(text, i).is_some())
        .map_or(ceiling, |i| i.max(range.end));
    start..end
}

/// The length of the line end at `i`, if one starts there.
fn line_end_len(text: &[u8], i: usize) -> Option<usize> {
    match text.get(i..)? {
        [b'\n', ..] => Some(1),
        [b'\\', b'n' | b'r', ..] => Some(2),
        _ => None,
    }
}

/// Shannon entropy as gitleaks computes it (`detect/utils.go:117-134`): character counts over
/// the byte length. Each byte of invalid UTF-8 counts as one U+FFFD, as Go's `range` reads it.
fn shannon_entropy(data: &[u8]) -> f64 {
    let mut counts: BTreeMap<char, u32> = BTreeMap::new();
    for chunk in data.utf8_chunks() {
        let invalid = chunk.invalid().iter().map(|_| char::REPLACEMENT_CHARACTER);
        for c in chunk.valid().chars().chain(invalid) {
            *counts.entry(c).or_default() += 1;
        }
    }
    #[expect(
        clippy::cast_precision_loss,
        reason = "a secret is far shorter than 2^52 bytes"
    )]
    let length = data.len() as f64;
    counts
        .values()
        .map(|count| {
            let frequency = f64::from(*count) / length;
            -frequency * frequency.log2()
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use proptest::strategy::{Strategy, ValueTree};
    use proptest::test_runner::TestRunner;
    use sha2::{Digest, Sha256};

    use super::*;

    /// A hook or a hand edit that rewrites the vendored file fails here: its body must still
    /// hash to the SHA-256 its header records.
    #[test]
    fn the_vendored_file_is_upstreams_bytes() {
        let (header, body) = GITLEAKS_TOML
            .split_once("\n#\n")
            .expect("a header ends with a lone #");
        let recorded = header
            .split_once("SHA-256 ")
            .and_then(|(_, rest)| rest.get(..64))
            .expect("the header records a SHA-256");
        let actual = Sha256::digest(body)
            .iter()
            .fold(String::new(), |mut hex, byte| {
                write!(hex, "{byte:02x}").expect("writing to a String cannot fail");
                hex
            });
        assert_eq!(actual, recorded);
    }

    #[test]
    fn every_vendored_text_rule_compiles() {
        // 222 rules, less the 5 that also need a file path (pkcs12-file matches a path only),
        // plus scry's seven added rules.
        assert_eq!(RuleSet::local(&[]).rules.len(), 224);
    }

    /// The transform in `allow_json_escapes` reads four shapes of the vendored regexes; a
    /// re-vendoring that changes how many have any fails here, not silently.
    #[test]
    fn the_vendored_rules_still_have_the_shapes_the_json_escape_transform_reads() {
        let regexes: Vec<String> = RuleFile::vendored()
            .rules
            .into_iter()
            .filter(RuleSpec::scans_text)
            .filter_map(|spec| spec.regex)
            .collect();
        let rule_count =
            |is_shape: fn(&String) -> bool| regexes.iter().filter(|r| is_shape(r)).count();
        // `atlassian-api-token` holds the token end twice.
        let token_end_copies: usize = regexes.iter().map(|r| r.matches(TOKEN_END).count()).sum();
        assert_eq!(token_end_copies, 151);
        assert_eq!(rule_count(|r| r.contains(TOKEN_END)), 150);
        assert_eq!(
            rule_count(|r| r.trim_start_matches("(?i)").starts_with(r"\b")),
            67
        );
        // Each of the 100 keyed rules holds each quote run exactly once.
        let run_count = |run: &str| {
            regexes
                .iter()
                .filter(|r| r.matches(run).count() == 1)
                .count()
        };
        assert_eq!(run_count(KEY_QUOTES), 100);
        assert_eq!(run_count(VALUE_QUOTES), 100);
    }

    /// The specs of one vendored rule, `id = "x"`, whose regex is `regex`.
    fn vendored_specs(regex: &str) -> Vec<RuleSpec> {
        let spec = format!("id = 'x'\ndescription = 'x'\nregex = '''{regex}'''");
        vec![toml::from_str(&spec).expect("a rule parses")]
    }

    fn change_file(text: &str) -> ChangeFile {
        toml::from_str(text).expect("a change file parses")
    }

    #[test]
    fn a_change_replaces_the_regex_it_names() {
        let mut specs = vendored_specs("old");
        change_file("[[rules]]\nid = 'x'\n[rules.regex]\nreplaces = 'old'\nwith = 'new'")
            .apply(&mut specs);
        assert_eq!(specs[0].regex.as_deref(), Some("new"));
    }

    /// A re-vendoring that changed the regex scry replaced fails, so the replacement is checked
    /// against the new one.
    #[test]
    #[should_panic(expected = "replaces a regex of x that the vendored rule no longer has")]
    fn a_change_to_a_regex_the_vendored_rule_no_longer_has_fails() {
        change_file("[[rules]]\nid = 'x'\n[rules.regex]\nreplaces = 'old'\nwith = 'new'")
            .apply(&mut vendored_specs("changed upstream"));
    }

    #[test]
    #[should_panic(expected = "scry.toml's change to x changes nothing")]
    fn a_change_that_changes_nothing_fails() {
        change_file("[[rules]]\nid = 'x'").apply(&mut vendored_specs("old"));
    }

    #[test]
    fn a_change_file_adds_a_rule() {
        let mut specs = vendored_specs("old");
        change_file("[[added]]\nid = 'y'\ndescription = 'y'\nregex = 'new'").apply(&mut specs);
        assert_eq!(specs[1].id, "y");
    }

    /// A re-vendoring that adds a text rule scry added fails, so scry's is dropped or checked.
    #[test]
    #[should_panic(expected = "scry.toml adds x, a gitleaks text rule")]
    fn an_added_rule_a_vendored_rule_has_fails() {
        change_file("[[added]]\nid = 'x'\ndescription = 'x'\nregex = 'new'")
            .apply(&mut vendored_specs("old"));
    }

    #[test]
    fn a_brace_that_starts_no_repetition_is_literal() {
        let regex = compile(r"\${{[^}]+}}x{2}[{]").expect("compiles");
        assert!(regex.is_match(b"${{ secrets.TOKEN }}xx{"));
        assert!(!regex.is_match(b"${{ secrets.TOKEN }}x{"));
    }

    /// `pattern` without anchors and word boundaries, which proptest can't generate. Escapes
    /// and classes are copied whole.
    fn without_assertions(pattern: &str) -> String {
        let mut out = String::with_capacity(pattern.len());
        let mut chars = pattern.chars();
        let mut in_class = false;
        while let Some(c) = chars.next() {
            match c {
                '\\' => {
                    let escaped = chars.next().expect("a pattern does not end in a backslash");
                    if in_class || !matches!(escaped, 'b' | 'B' | 'A' | 'z') {
                        out.push(c);
                        out.push(escaped);
                    }
                }
                '[' if !in_class => {
                    in_class = true;
                    out.push(c);
                }
                ']' if in_class && !out.ends_with('[') && !out.ends_with("[^") => {
                    in_class = false;
                    out.push(c);
                }
                '^' | '$' if !in_class => {}
                _ => out.push(c),
            }
        }
        out
    }

    /// The table test: each rule finds a synthetic secret generated from its own pattern, after
    /// its first keyword, as text naming the service would have. Secrets are generated at run
    /// time, so none sits in the source. A rule passes when one of 64 deterministic samples is
    /// found: a random sample can fall under the entropy threshold or an allowlist.
    #[test]
    fn each_rule_finds_a_secret_generated_from_its_pattern() {
        let rules = RuleSet::local(&[]);
        let mut runner = TestRunner::deterministic();
        let file = RuleFile::vendored();
        let mut missed = Vec::new();
        for spec in file.rules.iter().filter(|spec| spec.scans_text()) {
            let rule_pattern = spec.regex.as_deref().expect("a text rule has a regex");
            let pattern = format!(
                "(?-u){}",
                escape_literal_braces(&without_assertions(rule_pattern))
            );
            let strategy = proptest::string::bytes_regex(&pattern)
                .unwrap_or_else(|e| panic!("cannot generate from {}: {e}", spec.id));
            let found = (0..64).any(|_| {
                let sample = strategy.new_tree(&mut runner).expect("a sample").current();
                let text = [spec.keywords[0].as_bytes(), b" ", &sample, b" x"].concat();
                rules.scan(&text).iter().any(|m| *m.rule == spec.id)
            });
            if !found {
                missed.push(spec.id.as_str());
            }
        }
        assert_eq!(missed, Vec::<&str>::new());
    }

    #[test]
    fn entropy_counts_characters_over_bytes() {
        assert!(shannon_entropy(b"aaaa").abs() < f64::EPSILON);
        assert!((shannon_entropy(b"abcd") - 2.0).abs() < 1e-9);
        // Two 2-byte characters: two symbols over four bytes, as gitleaks computes it.
        assert!((shannon_entropy("éè".as_bytes()) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn a_range_runs_on_to_the_end_of_the_character_it_cuts() {
        // (text, range end, expected end); every range starts at 0.
        let cases: [(&[u8], usize, usize); 13] = [
            (b"ab", 1, 1),
            ("aé".as_bytes(), 2, 3),
            ("a€".as_bytes(), 2, 4),
            ("a€".as_bytes(), 3, 4),
            ("a😀".as_bytes(), 2, 5),
            ("a😀".as_bytes(), 4, 5),
            ("éa".as_bytes(), 2, 2),
            ("éè".as_bytes(), 2, 2),
            // Stray continuation bytes after an ASCII end or an invalid lead byte stay out,
            // as do the bytes after a lead whose character is cut short.
            (b"a\x80", 1, 1),
            (b"a\xff\x80\x80", 2, 2),
            (b"a\xe2\x82x", 2, 2),
            (b"a\x80\x80\x80\x80\x80", 6, 6),
            ("é".as_bytes(), 0, 0),
        ];
        for (text, end, expected) in cases {
            assert_eq!(to_char_end(text, 0..end), 0..expected, "{text:?} 0..{end}");
        }
    }

    /// No vendored allowlist reaches the AND condition on text, so a hand-written one pins it.
    #[test]
    fn an_and_allowlist_needs_each_of_its_checks() {
        let allowlist = |spec: &str| {
            Allowlist::new(toml::from_str(spec).expect("parses"), "test").expect("applies to text")
        };
        let allows = |allowlist: &Allowlist, secret: &[u8]| {
            allowlist.allows(&Candidate {
                secret,
                matched: secret,
                line: secret,
            })
        };
        let both = allowlist("condition = 'AND'\nregexes = ['^x']\nstopwords = ['abc']");
        assert!(allows(&both, b"xabc"));
        assert!(!allows(&both, b"xyz"));
        assert!(!allows(&both, b"yabc"));
        let regex_only = allowlist("condition = 'AND'\nregexes = ['^x']");
        assert!(allows(&regex_only, b"xyz"));
        assert!(!allows(&regex_only, b"yx"));
        let stopword_only = allowlist("condition = 'AND'\nstopwords = ['abc']");
        assert!(allows(&stopword_only, b"yabc"));
        assert!(!allows(&stopword_only, b"xyz"));
    }

    #[test]
    fn a_match_loses_only_its_outer_newlines() {
        assert_eq!(trim_newlines(b"\n\nab\ncd\n", 0..8), 2..7);
        assert_eq!(trim_newlines(b"x\nab\n", 1..5), 2..4);
        assert_eq!(trim_newlines(b"\n\n", 0..2), 2..2);
    }

    #[test]
    fn a_line_starts_after_the_line_end_before_it() {
        // (text, range, expected line)
        let cases: [(&[u8], Range<usize>, Range<usize>); 7] = [
            (b"ab\ncd", 3..5, 3..5),
            (b"ab\\ncd", 4..6, 4..6),
            (b"x\\ncd\\nef", 3..5, 3..5),
            // With several line ends before it, a line starts after the nearest one.
            (b"a\nb\ncd", 4..6, 4..6),
            (b"a\nb\\ncd", 5..7, 5..7),
            (b"a\\nb\ncd", 5..7, 5..7),
            // A match that starts inside an escaped newline starts its line.
            (b"a\\nb", 2..4, 2..4),
        ];
        for (text, range, expected) in cases {
            assert_eq!(line_around(text, &range), expected, "{text:?} {range:?}");
        }
    }

    /// One 8 MiB record that names every text rule's keywords runs every rule over all of it, the
    /// slowest input measured.
    #[test]
    fn an_8_mib_record_naming_every_keyword_scans_in_bounded_time() {
        let file = RuleFile::vendored();
        let keywords: Vec<&str> = file
            .rules
            .iter()
            .filter(|spec| spec.scans_text())
            .flat_map(|spec| spec.keywords.iter().map(String::as_str))
            .collect();
        let token = crate::tests::token(crate::tests::ALNUM, 40);
        let line = format!("{} {token} = \"some value\"\n", keywords.join(" "));
        let record = line.repeat(8 * 1024 * 1024 / line.len() + 1);
        let rules = RuleSet::local(&[]);

        #[expect(clippy::disallowed_methods, reason = "the test times the scan")]
        let start = std::time::Instant::now();
        rules.scan(record.as_bytes());
        let elapsed = start.elapsed();
        // About 1.5 s in a release build and 4 to 6 s in a dev one.
        assert!(elapsed < std::time::Duration::from_secs(20), "{elapsed:?}");
    }
}
