//! What the histories' models cost, copied by hand from the providers' pages and not from scry's
//! price catalog: <https://platform.claude.com/docs/en/about-claude/pricing>, read on 2026-12-31.

use crate::Tokens;

/// A model the histories ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    /// `claude-opus-5-5`.
    Opus,
    /// `claude-haiku-5-5`, which costs five times as much above a prompt of 100,000 tokens.
    Haiku,
}

impl Model {
    /// Every model the histories ask.
    pub const ALL: [Self; 2] = [Self::Opus, Self::Haiku];

    /// The model's id.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Opus => "claude-opus-5-5",
            Self::Haiku => "claude-haiku-5-5",
        }
    }

    /// The cost of a request of `tokens`, in billionths of a dollar, or the most 64 bits hold, which
    /// a reader that counts an absurd reply can reach.
    pub const fn cost_nano_usd(self, tokens: &Tokens) -> u64 {
        // A token's price in billionths of a dollar: a dollar per million tokens is 1,000.
        let [input, read, write_5m, write_1h, output] = match self {
            Self::Opus => [4_000, 200, 5_000, 8_000, 20_000],
            Self::Haiku if tokens.prompt() > 100_000 => [500, 50, 625, 1_000, 2_500],
            Self::Haiku => [100, 10, 125, 200, 500],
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
