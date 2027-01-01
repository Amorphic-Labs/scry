//! What the histories' models cost, copied by hand from the providers' pages and not from scry's
//! price catalog: <https://platform.claude.com/docs/en/about-claude/pricing>,
//! <https://developers.openai.com/api/docs/pricing> and, for the day a price changed,
//! <https://developers.openai.com/api/docs/changelog>, read on 2026-12-31.

use crate::Tokens;

/// A model the histories ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// `claude-opus-5-5`.
    Opus,
    /// `claude-haiku-5-5`, which costs five times as much above a prompt of 100,000 tokens.
    Haiku,
    /// `gpt-5.6-sol`, which costs less from 2026-08-21 on.
    Sol,
    /// `gpt-5.6-terra`.
    Terra,
}

/// 2026-08-21T00:00:00Z in milliseconds since the Unix epoch.
const PROMOTION_START_MS: i64 = 1_787_270_400_000;

impl Model {
    /// Every model the histories ask.
    pub const ALL: [Self; 4] = [Self::Opus, Self::Haiku, Self::Sol, Self::Terra];

    /// The model's id.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opus => "claude-opus-5-5",
            Self::Haiku => "claude-haiku-5-5",
            Self::Sol => "gpt-5.6-sol",
            Self::Terra => "gpt-5.6-terra",
        }
    }

    /// The cost of a request of `tokens` made at `at_ms`, in billionths of a dollar, or the most 64
    /// bits hold, which a reader that counts an absurd reply can reach.
    pub const fn cost_nano_usd(self, tokens: &Tokens, at_ms: i64) -> u64 {
        // A token's price in billionths of a dollar: a dollar per million tokens is 1,000.
        let [input, read, write_5m, write_1h, output] = match self {
            Self::Opus => [4_000, 200, 5_000, 8_000, 20_000],
            Self::Haiku if tokens.prompt() > 100_000 => [500, 50, 625, 1_000, 2_500],
            Self::Haiku => [100, 10, 125, 200, 500],
            Self::Sol if at_ms < PROMOTION_START_MS => [5_000, 500, 6_250, 12_500, 30_000],
            Self::Sol => [4_000, 400, 5_000, 10_000, 20_000],
            Self::Terra => [2_000, 200, 2_500, 5_000, 12_000],
        };
        tokens
            .input_uncached
            .saturating_mul(input)
            .saturating_add(tokens.cache_read.saturating_mul(read))
            .saturating_add(tokens.cache_write_5m.saturating_mul(write_5m))
            .saturating_add(tokens.cache_write_1h.saturating_mul(write_1h))
            .saturating_add(tokens.output.saturating_mul(output))
    }
}
