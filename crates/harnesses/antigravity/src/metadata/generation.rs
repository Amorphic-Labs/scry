//! The subset of agy 1.6.1's step and generator metadata needed for timing. Unknown protobuf
//! fields, including request bodies, stay local.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use chrono::{DateTime, Utc};
use prost::Message;
use rusqlite::{Connection, OptionalExtension as _};
use scry_schema::AntigravityGenerationRow;
use tokio_util::sync::CancellationToken;

use super::{Generation, database::Revision};

#[derive(Message)]
struct Stamp {
    #[prost(int64, tag = "1")]
    seconds: i64,
    #[prost(int32, tag = "2")]
    nanos: i32,
}

impl Stamp {
    fn instant(&self) -> Option<DateTime<Utc>> {
        let nanos = u32::try_from(self.nanos).ok()?;
        let at = DateTime::from_timestamp(self.seconds, nanos)?;
        at.timestamp_nanos_opt()?;
        (nanos < 1_000_000_000).then_some(at)
    }

    fn duration_ms(&self) -> Option<u64> {
        let nanos = u64::try_from(self.nanos).ok()?;
        if nanos >= 1_000_000_000 {
            return None;
        }
        u64::try_from(self.seconds)
            .ok()?
            .checked_mul(1000)?
            .checked_add(nanos / 1_000_000)
    }
}

#[derive(Message)]
struct PlannerStep {
    #[prost(message, optional, tag = "1")]
    created_at: Option<Stamp>,
    #[prost(message, optional, tag = "7")]
    finished_generating_at: Option<Stamp>,
    #[prost(message, optional, tag = "9")]
    usage: Option<Usage>,
    #[prost(string, tag = "12")]
    execution_id: String,
}

#[derive(Message)]
struct Usage {
    #[prost(uint64, optional, tag = "3")]
    output: Option<u64>,
    #[prost(uint64, optional, tag = "9")]
    thinking: Option<u64>,
}

#[derive(Message)]
struct Generator {
    #[prost(message, optional, tag = "1")]
    chat_model: Option<ChatModel>,
    #[prost(uint64, repeated, tag = "2")]
    step_indices: Vec<u64>,
    #[prost(string, tag = "4")]
    execution_id: String,
}

#[derive(Message)]
struct ChatModel {
    #[prost(message, optional, tag = "11")]
    time_to_first_token: Option<Stamp>,
    #[prost(string, optional, tag = "19")]
    response_model: Option<String>,
}

impl PlannerStep {
    fn measurement(self, step_index: u64, generator: Generator) -> Option<Generation> {
        if self.execution_id.is_empty() || self.execution_id != generator.execution_id {
            return None;
        }
        let start = self.created_at?.instant()?;
        let end = self.finished_generating_at?.instant()?;
        let elapsed_ms = AntigravityGenerationRow::duration_ms(start, end)?;
        let model = generator.chat_model.unwrap_or_default();
        let ttft_ms = model
            .time_to_first_token
            .as_ref()
            .and_then(Stamp::duration_ms)
            .filter(|&ms| ms <= elapsed_ms);
        let output_reasoning = self.usage.and_then(|usage| {
            usage
                .thinking
                .zip(usage.output)
                .and_then(|(thinking, output)| (thinking <= output).then_some(thinking))
        });
        Some(Generation {
            step_index,
            start,
            end,
            ttft_ms,
            output_reasoning,
            response_model: model
                .response_model
                .filter(|name| name.len() <= 1024)
                .and_then(|model| model.parse().ok()),
        })
    }
}

/// Only projected revisions are remembered, never the generator's private payload.
#[derive(Default)]
pub(super) struct History {
    last_index: Option<i64>,
    exported: BTreeSet<u64>,
    revision: Option<Revision>,
    sweep: Option<Sweep>,
}

/// Freeze the upper bound so a continuously growing tail cannot outrun a sweep.
#[derive(Clone, Copy)]
struct Sweep {
    next: i64,
    end: i64,
    revision: Revision,
}

impl History {
    /// Keep polling while older rows may have late updates, even after appends stop.
    pub(super) fn needs_reconciliation(&self) -> bool {
        self.sweep.is_some()
    }

    /// Reads new planner measurements in the same SQLite snapshot as their generators.
    pub(super) fn read(
        &mut self,
        db: &Connection,
        revision: Revision,
        cancel: &CancellationToken,
    ) -> rusqlite::Result<Vec<Generation>> {
        let latest: Option<i64> =
            db.query_row("SELECT max(idx) FROM gen_metadata", [], |row| row.get(0))?;
        // Read the new tail and the preceding generator immediately. Earlier
        // changes get a fixed budget on every poll, including busy ones.
        let first = self
            .last_index
            .zip(latest)
            .map_or(i64::MIN, |(last, newest)| last.min(newest));
        let mut sweep = self.sweep.or_else(|| {
            (self.revision != Some(revision) && first > i64::MIN).then_some(Sweep {
                next: i64::MIN,
                end: first,
                revision,
            })
        });
        let mut measurements = Vec::new();
        if let Some(page) = sweep {
            let next: Option<i64> = db
                .query_row(
                    "SELECT idx FROM gen_metadata WHERE idx >= ?1 AND idx < ?2
                     ORDER BY idx LIMIT 1 OFFSET 32",
                    [page.next, page.end],
                    |row| row.get(0),
                )
                .optional()?;
            measurements = read_range(
                db,
                page.next,
                next.unwrap_or(page.end).checked_sub(1),
                cancel,
            )?;
            sweep = match next {
                Some(next) => Some(Sweep { next, ..page }),
                None if page.revision != revision && first > i64::MIN => Some(Sweep {
                    next: i64::MIN,
                    end: first,
                    revision,
                }),
                None => None,
            };
        }
        measurements.extend(read_range(db, first, latest, cancel)?);
        // Commit the in-memory position only after both SQLite reads succeeded.
        self.last_index = latest;
        self.sweep = sweep;
        self.revision = Some(revision);
        measurements.retain(|measurement| {
            let mut hasher = DefaultHasher::new();
            measurement.hash(&mut hasher);
            self.exported.insert(hasher.finish())
        });
        Ok(measurements)
    }
}

fn read_range(
    db: &Connection,
    first: i64,
    last: Option<i64>,
    cancel: &CancellationToken,
) -> rusqlite::Result<Vec<Generation>> {
    let mut planner = db.prepare(
        "SELECT metadata FROM steps WHERE idx = ?1 AND step_type = 15 AND status = 3
         AND typeof(metadata) = 'blob' AND length(metadata) <= 1048576",
    )?;
    let mut generators = db.prepare(
        "SELECT data FROM gen_metadata WHERE idx BETWEEN ?1 AND ?2 AND typeof(data) = 'blob'
         AND length(data) <= 16777216 ORDER BY idx",
    )?;
    let mut rows = generators.query((first, last))?;
    let mut measurements = Vec::new();
    while !cancel.is_cancelled() {
        let Some(row) = rows.next()? else { break };
        let Ok(generator) = Generator::decode(row.get_ref(0)?.as_blob().unwrap_or_default()) else {
            continue;
        };
        let Some(&index) = generator.step_indices.first() else {
            continue;
        };
        let Ok(key) = i64::try_from(index) else {
            continue;
        };
        let bytes: Option<Vec<u8>> = planner.query_row([key], |row| row.get(0)).optional()?;
        if let Some(bytes) = bytes
            && let Ok(step) = PlannerStep::decode(bytes.as_slice())
            && let Some(measurement) = step.measurement(index, generator)
        {
            measurements.push(measurement);
        }
    }
    Ok(measurements)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_export_only_new_measurements_and_reconcile_older_pages_while_busy() {
        let db = Connection::open_in_memory().expect("fixture");
        db.execute_batch(
            "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER, status INTEGER, metadata BLOB);
             CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB);
             INSERT INTO steps VALUES (1, 15, 3, X'0a0b0880f2d6ca061080e1eb173a0c0880f2d6ca061080cee4cd024a041828480c620474657374');
             INSERT INTO steps SELECT 2, step_type, status, metadata FROM steps;
             INSERT INTO steps SELECT 3, step_type, status, metadata FROM steps WHERE idx = 1;
             INSERT INTO gen_metadata VALUES (1, X'120101220474657374'), (2, X'120102220474657374');
             WITH RECURSIVE older(n) AS (SELECT 3 UNION ALL SELECT n+1 FROM older WHERE n<40)
             INSERT INTO gen_metadata SELECT n, X'ff' FROM older;"
        ).expect("two completed steps without chat models");
        let mut history = History::default();
        let cancel = CancellationToken::new();
        let mut revision = Revision::default();
        let initial = history.read(&db, revision, &cancel).expect("first read");
        assert_eq!(initial.len(), 2);
        assert_eq!(initial[0].output_reasoning, Some(12));
        assert_eq!(initial[0].ttft_ms, None);
        assert_eq!(initial[0].response_model, None);
        db.execute_batch(
            "UPDATE gen_metadata SET data = X'1201012204746573740a095a07080010809c9c39' WHERE idx = 35;
             INSERT INTO gen_metadata VALUES (41, X'120103220474657374');"
        ).expect("append and late update");
        revision.summary += chrono::TimeDelta::seconds(1);
        let appended = history.read(&db, revision, &cancel).expect("tail");
        assert_eq!(appended.len(), 1);
        assert_eq!(appended[0].step_index, 3);
        assert!(history.needs_reconciliation());
        db.execute_batch("INSERT INTO gen_metadata VALUES (42, X'ff')")
            .expect("continued append");
        revision.summary += chrono::TimeDelta::seconds(1);
        let revised = history
            .read(&db, revision, &cancel)
            .expect("reconciliation");
        assert_eq!(revised.len(), 1);
        assert_eq!(revised[0].step_index, 1);
        assert_eq!(revised[0].ttft_ms, Some(120));
        for _ in 0..2 {
            assert!(
                history
                    .read(&db, revision, &cancel)
                    .expect("repeat")
                    .is_empty()
            );
        }
        assert!(!history.needs_reconciliation());
    }

    #[test]
    fn a_reused_step_index_cannot_borrow_timing_from_a_different_execution() {
        let measure = |execution: &str, end: i64| {
            let step = PlannerStep {
                created_at: Some(Stamp {
                    seconds: 10,
                    nanos: 0,
                }),
                finished_generating_at: Some(Stamp {
                    seconds: end,
                    nanos: 0,
                }),
                usage: Some(Usage {
                    output: Some(8),
                    thinking: Some(9),
                }),
                execution_id: "first".into(),
            };
            step.measurement(
                1,
                Generator {
                    step_indices: vec![1],
                    execution_id: execution.into(),
                    chat_model: Some(ChatModel {
                        time_to_first_token: Some(Stamp {
                            seconds: 2,
                            nanos: 0,
                        }),
                        response_model: None,
                    }),
                },
            )
        };
        assert!(measure("second", 11).is_none());
        assert!(measure("first", 9).is_none());
        let call = measure("first", 11).expect("valid interval");
        assert_eq!(call.ttft_ms, None);
        assert_eq!(call.output_reasoning, None);
        assert_eq!(measure("first", 12).expect("at finish").ttft_ms, Some(2000));
    }
}
