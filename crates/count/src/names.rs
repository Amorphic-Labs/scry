//! Model ids checked against both the catalog and the stored price dictionaries.

pub(crate) const FINE_TUNES: &[(&str, Option<&str>)] = &[
    ("ft:gpt-4o-2024-08-06:org:task:id", Some("ft:gpt-4o")),
    ("ft:gpt-4o-mini-2024-07-18:org::id", Some("ft:gpt-4o-mini")),
    (
        "ft:gpt-3.5-turbo-0125:org:task:id",
        Some("ft:gpt-3.5-turbo-"),
    ),
    (
        "gpt-4o-mini-2024-07-18.ft-example",
        Some("gpt-4o-mini-2024-07-18.ft-"),
    ),
    ("ft:gpt-4o-other-2024-08-06:org:task:id", None),
    ("anthropic.gpt-4o", None),
    ("gpt-4o@latest", None),
];

pub(crate) const DATES: &[(&str, &str)] = &[
    ("claude-sonnet-4-5-20250929", "claude-sonnet-4-5"),
    ("claude-opus-5-6-20270104", "claude-opus-5-6"),
    ("gpt-6.2-astra-2026-12-11", "gpt-6.2-astra"),
    // Another name genai-prices gives the model, with a day after it.
    ("claude-4.5-haiku-20251001", "claude-haiku-4-5"),
];

pub(crate) const DATES_UNKNOWN: &[&str] = &[
    "claude-opus-5-7",
    "claude-opus-5-6-mini",
    "claude-opus-5-6-20271301",
    "claude-opus-5-6-20270104-mini",
    "claude-sonnet-5-60",
    "claude-opus-50",
    "gpt-6.2-astra-mini",
    "gpt-6.2-astra-2026-12-41",
    "gpt-5-nano-2",
    "my-moderation-model",
    "@20250929",
    "",
];

pub(crate) const SPELLINGS: &[(&str, &str)] = &[
    (
        "anthropic.claude-sonnet-4-5-20250929-v1:0",
        "claude-sonnet-4-5",
    ),
    (
        "us.anthropic.claude-sonnet-4-5-20250929-v1:0",
        "claude-sonnet-4-5",
    ),
    (
        "global.anthropic.claude-sonnet-4-5-20250929-v1:0[1m]",
        "claude-sonnet-4-5",
    ),
    ("us-gov.anthropic.claude-opus-4-6-v1", "claude-opus-4-6"),
    (
        "arn:aws:bedrock:us-east-2:000000000000:inference-profile/eu.anthropic.claude-opus-5-5",
        "claude-opus-5-5",
    ),
    ("claude-sonnet-4-5@20250929", "claude-sonnet-4-5"),
    ("claude-opus-4-6@default", "claude-opus-4-6"),
    ("claude-3-5-sonnet-v2@20241022", "claude-3-5-sonnet"),
    ("claude-opus-4-6[1m]", "claude-opus-4-6"),
    ("claude-sonnet-4-5-20250929[1m]", "claude-sonnet-4-5"),
];

pub(crate) const SPELLINGS_UNKNOWN: &[&str] = &[
    // A version only follows the name in Bedrock's and Vertex AI's spellings.
    "claude-opus-5-6-v2",
    "us.anthropic.claude-opus-7-v1:0",
    "claude-opus-7@default",
    "claude-opus-5-6[2m]",
    "arn:aws:bedrock:us-east-2:000000000000:application-inference-profile/a1b2c3",
];

pub(crate) fn cases() -> impl Iterator<Item = (&'static str, Option<&'static str>)> {
    FINE_TUNES
        .iter()
        .copied()
        .chain(
            DATES
                .iter()
                .chain(SPELLINGS)
                .map(|&(id, name)| (id, Some(name))),
        )
        .chain(
            DATES_UNKNOWN
                .iter()
                .chain(SPELLINGS_UNKNOWN)
                .map(|&id| (id, None)),
        )
}
