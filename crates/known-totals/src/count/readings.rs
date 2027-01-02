//! What cumulative readings add beyond the distinct requests in the same files.

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde_json::Value;

use super::{CountedCall, Tokens, claude_model};

/// Tokens the harness reports without a matching request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unlisted {
    /// The harness's session id.
    pub session: String,
    /// The file that holds the closing reading.
    pub path: PathBuf,
    /// The increase left after counting recorded requests.
    pub tokens: Tokens,
    /// Whether two readings place these tokens.
    pub source: Source,
}

/// How closely the file places an increase.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// The same model and day cover the whole interval.
    Inferred {
        /// The model at both readings.
        model: String,
        /// Time of the closing reading.
        at: DateTime<Utc>,
    },
    /// Neither a model nor a day can safely be assigned.
    Unexplained,
}

#[derive(Debug)]
pub(super) struct Reading {
    pub at: Option<DateTime<Utc>>,
    pub model: Option<String>,
    pub total: Tokens,
    pub is_carried: bool,
    pub switched: bool,
    pub start: Option<i64>,
}

impl Tokens {
    pub(super) fn remaining(self, known: Self) -> Self {
        // Older cost-state lines combine both lifetimes. Subtract all known writes
        // before splitting the remainder, or an hour-long write can count twice.
        let writes = |t: Self| t.cache_write_5m.saturating_add(t.cache_write_1h);
        let remaining = writes(self).saturating_sub(writes(known));
        let hour = self
            .cache_write_1h
            .saturating_sub(known.cache_write_1h)
            .min(remaining);
        Self {
            input_uncached: self.input_uncached.saturating_sub(known.input_uncached),
            cache_read: self.cache_read.saturating_sub(known.cache_read),
            cache_write_5m: remaining - hour,
            cache_write_1h: hour,
            output: self.output.saturating_sub(known.output),
        }
    }

    pub(super) fn claude_total(usage: &Value) -> Option<Self> {
        let count = |name: &str| {
            usage
                .get(name)
                .map_or(Some(0), Value::as_u64)
                .filter(|n| *n <= 1 << 53)
        };
        let hour = count("cacheCreationEphemeral1hInputTokens")?;
        Some(Self {
            input_uncached: count("inputTokens")?,
            cache_read: count("cacheReadInputTokens")?,
            cache_write_5m: count("cacheCreationInputTokens")?.checked_sub(hour)?,
            cache_write_1h: hour,
            output: count("outputTokens")?,
        })
    }
}

impl Reading {
    fn increase(&self, previous: Option<&Self>) -> (Tokens, Source) {
        let before = previous.map_or_else(Tokens::default, |p| p.total);
        let reset = previous.is_some_and(|p| self.start != p.start)
            || before.remaining(self.total) != Tokens::default();
        if reset {
            return (self.total, Source::Unexplained);
        }
        let same_day = |at: DateTime<Utc>| {
            previous.is_none_or(|p| {
                p.model == self.model && p.at.is_some_and(|old| old.date_naive() == at.date_naive())
            })
        };
        let source = match (&self.model, self.at) {
            (Some(model), Some(at)) if !self.switched && same_day(at) => Source::Inferred {
                model: model.clone(),
                at,
            },
            _ => Source::Unexplained,
        };
        (self.total.remaining(before), source)
    }
}

// Claude keeps one counter per model. Codex keeps one across model changes.
type Series = BTreeMap<(PathBuf, usize), Reading>;

#[derive(Default)]
pub(super) struct Readings {
    series: BTreeMap<(String, Option<String>), Series>,
    pub(super) parents: BTreeMap<String, String>,
}

impl Readings {
    pub(super) fn mark_initial(&mut self, session: &str, model: Option<&str>) {
        if let Some(first) = self
            .series
            .get_mut(&(session.to_owned(), model.map(str::to_owned)))
            .and_then(|series| series.values_mut().next())
        {
            first.is_carried = true;
        }
    }

    // A fork can copy several totals, with model output between them. They set
    // its baseline but all the increases belong to its ancestors.
    pub(super) fn mark_copies(&mut self, session: &str, ancestors: &HashSet<&str>) {
        if ancestors.is_empty() {
            return;
        }
        if let Some(readings) = self.series.get_mut(&(session.to_owned(), None)) {
            for reading in readings.values_mut() {
                let total = reading.total.prompt() + reading.total.output;
                if !ancestors.contains(total.to_string().as_str()) {
                    break;
                }
                reading.is_carried = true;
            }
        }
    }

    pub(super) fn insert(
        &mut self,
        session: &str,
        counter: Option<String>,
        path: PathBuf,
        line: usize,
        reading: Reading,
    ) {
        self.series
            .entry((session.to_owned(), counter))
            .or_default()
            .insert((path, line), reading);
    }

    pub(super) fn unlisted(self, calls: &[CountedCall]) -> Vec<Unlisted> {
        let mut by_session = BTreeMap::<_, Vec<_>>::new();
        for call in calls {
            // Claude's session balance includes its subagents' calls.
            let session = self.parents.get(&call.session).unwrap_or(&call.session);
            by_session.entry(session).or_default().push(call);
        }
        let mut unlisted = Vec::new();
        for ((session, counter), readings) in self.series {
            let mut requests = by_session
                .get(&session)
                .into_iter()
                .flatten()
                .filter(|call| {
                    counter.is_none()
                        || call.model.as_deref().map(claude_model) == counter.as_deref()
                })
                .peekable();
            let mut previous = None;
            let mut credit = Tokens::default();
            let first = unlisted.len();
            for (place, reading) in &readings {
                while let Some(call) =
                    requests.next_if(|c| (&c.path, c.line) <= (&place.0, place.1))
                {
                    credit += call.tokens;
                }
                let (rise, source) = reading.increase(previous);
                previous = Some(reading);
                if reading.is_carried {
                    credit = Tokens::default();
                    continue;
                }
                let tokens = rise.remaining(credit);
                credit = credit.remaining(rise);
                if tokens != Tokens::default() {
                    unlisted.push(Unlisted {
                        session: session.clone(),
                        path: place.0.clone(),
                        tokens,
                        source,
                    });
                }
            }
            // A late record replaces an inferred amount, including after the final reading.
            for call in requests {
                credit += call.tokens;
            }
            for amount in unlisted[first..].iter_mut().rev() {
                let tokens = amount.tokens;
                amount.tokens = tokens.remaining(credit);
                credit = credit.remaining(tokens);
            }
        }
        unlisted.retain(|amount| amount.tokens != Tokens::default());
        unlisted
    }
}
