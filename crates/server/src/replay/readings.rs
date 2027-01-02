//! The files written anew, as the server follows them. The runner looks at what each one replaced
//! when an agent says it was read whole, and again when a scan pass meets a line that bears on it,
//! so the records may arrive in any order.

use std::collections::{BTreeSet, HashMap};
use std::sync::RwLock;

use scry_pipeline::{Harness, HostReading, Marks, RawRecord, Replacement};
use scry_schema::RawTable;
use scry_store::server::purge::PurgedTable;
use scry_store::server::readings::{FileReadingId, StoredReading};
use scry_store::server::replay::ReplayTrigger;
use scry_store::{Postgres, PostgresError, RAW_READ_BUDGET_BYTES};
use tracing::debug;

use super::{LISTED_BLOCKS_PER_READ, ListedReads, REPLAY_PROGRESS, ReplayError, Runner};
use crate::{ServerError, Stores};

/// What the known readings wait for, by [`RawRecord::line_key`].
#[derive(Debug, Default)]
pub(crate) struct Readings(RwLock<HashMap<Box<str>, Vec<Awaited>>>);

/// A reading that a line under its key before `end` bears on.
#[derive(Clone, Copy, Debug)]
struct Awaited {
    reading: FileReadingId,
    end: u64,
}

impl Readings {
    /// Follows `readings`, each of which waits for the lines of the readings it lists and, until
    /// it is whole, for its own.
    pub(crate) fn follow(&self, readings: &[StoredReading]) {
        let mut awaited = self.0.write().expect("not poisoned");
        for stored in readings {
            for (key, end) in stored
                .reading
                .line_keys()
                .skip(usize::from(stored.is_whole))
            {
                awaited.entry(key).or_default().push(Awaited {
                    reading: stored.id,
                    end,
                });
            }
        }
    }

    /// Waits for no more lines of `stored`'s own, which are all stored.
    fn complete(&self, stored: &StoredReading) {
        let mut awaited = self.0.write().expect("not poisoned");
        let own = stored.reading.line_keys().next();
        if let Some(readings) = own.and_then(|(key, _)| awaited.get_mut(&key)) {
            readings.retain(|awaited| awaited.reading != stored.id);
        }
    }

    /// Has the runner look at each reading that one of `records`, which are stored in raw, bears
    /// on.
    pub(crate) async fn note(
        &self,
        postgres: &Postgres,
        records: &[RawRecord],
    ) -> Result<(), PostgresError> {
        let due = self.waiting_for(records);
        if due.is_empty() {
            return Ok(());
        }
        postgres.mark_readings_due(&due).await
    }

    /// Each reading that waits for one of `records`.
    fn waiting_for(&self, records: &[RawRecord]) -> Vec<FileReadingId> {
        let awaited = self.0.read().expect("not poisoned");
        if awaited.is_empty() {
            return Vec::new();
        }
        let due: BTreeSet<FileReadingId> = records
            .iter()
            .filter(|record| !record.is_replaced())
            .filter_map(RawRecord::line_key)
            .filter_map(|(key, offset)| Some((awaited.get(key)?, offset)))
            .flat_map(|(readings, offset)| {
                readings.iter().filter(move |awaited| offset < awaited.end)
            })
            .map(|awaited| awaited.reading)
            .collect();
        drop(awaited);
        due.into_iter().collect()
    }
}

impl Runner {
    /// Follows every known file written anew, before the first scan pass.
    pub(crate) async fn load_readings(&self, stores: &Stores) -> Result<(), ServerError> {
        let known = (stores.postgres.read_readings().await).map_err(ServerError::ReadReadings)?;
        self.readings.follow(&known);
        Ok(())
    }

    /// Marks the records that a later reading of their file replaced, and starts a replay of each
    /// session they gave rows to. A file is looked at once an agent said that it read it whole, and
    /// again after each scan pass that met a line which bears on it ([`Readings::note`]).
    pub(crate) async fn replace_records(&self, stores: &Stores) -> Result<(), ReplayError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let known_to = postgres
            .read_readings_known_to()
            .await
            .map_err(ReplayError::StoreReadings)?;
        let arrived = clickhouse
            .read_arrived_readings(known_to)
            .await
            .map_err(ReplayError::ReadReadings)?;
        let added = postgres
            .add_readings(&arrived)
            .await
            .map_err(ReplayError::StoreReadings)?;
        // Before the looks: a pass that met a line before this stored it before the look reads raw,
        // and a pass that meets one after this makes the reading due again.
        self.readings.follow(&added);
        let due = postgres
            .read_due_readings()
            .await
            .map_err(ReplayError::StoreReadings)?;
        if due.is_empty() {
            return Ok(());
        }
        let held = postgres
            .lock_replay_pass()
            .await
            .map_err(ReplayError::HoldReplayPass)?;
        let looked = self.look_at_due(stores, &due).await;
        held.release().await.map_err(ReplayError::HoldReplayPass)?;
        looked
    }

    /// Looks at each of `due`. The caller holds the replay pass's lock: a mark names its record by
    /// the place it was read at, which a rewrite of the table submitted meanwhile could change.
    async fn look_at_due(&self, stores: &Stores, due: &[StoredReading]) -> Result<(), ReplayError> {
        stores
            .clickhouse
            .wait_for_row_removals(Some(PurgedTable::Raw(RawTable::Logs)))
            .await
            .map_err(ReplayError::WaitForRowRemovals)?;
        for reading in due {
            self.look_at(stores, reading).await?;
        }
        Ok(())
    }

    /// Looks at what `stored` replaced.
    async fn look_at(&self, stores: &Stores, stored: &StoredReading) -> Result<(), ReplayError> {
        let Stores {
            clickhouse,
            postgres,
        } = stores;
        let reading = &stored.reading;
        let harness = self.owners.iter().find_map(|owner| {
            let streams = owner.streams.get(&RawTable::Logs)?;
            let harness = owner.harness.as_ref()?;
            streams.contains(&reading.closed.stream).then_some(harness)
        });
        let Some(harness) = harness else {
            // No record of the file counts. The harness's first scan makes the reading due again.
            return postgres
                .finish_reading_look(stored, stored.is_whole, &[])
                .await
                .map_err(ReplayError::StoreReadings);
        };
        let marks = self.prove(stores, reading, &**harness).await?;
        let is_whole = stored.is_whole || marks.is_some();
        let marks = marks.unwrap_or_default();
        clickhouse
            .mark_replaced(reading, &marks.added)
            .await
            .map_err(ReplayError::MarkReplaced)?;
        clickhouse
            .unmark_replaced(reading, &marks.removed)
            .await
            .map_err(ReplayError::MarkReplaced)?;
        let replays: Vec<ReplayTrigger> = marks
            .sessions
            .into_iter()
            .map(|session_id| ReplayTrigger::Session {
                tenant_id: reading.tenant_id,
                harness: harness.def().kind.clone(),
                session_id,
            })
            .collect();
        postgres
            .finish_reading_look(stored, is_whole, &replays)
            .await
            .map_err(ReplayError::StoreReadings)?;
        if is_whole {
            self.readings.complete(stored);
        }
        debug!(
            target: REPLAY_PROGRESS,
            reading = %reading.closed.reading,
            is_whole,
            marked = marks.added.len(),
            unmarked = marks.removed.len(),
            sessions = replays.len(),
            "file written anew looked at"
        );
        Ok(())
    }

    /// What `reading`, of a file of `harness`, changes in the marks of the stored records; `None`
    /// while a line of it is missing.
    async fn prove(
        &self,
        stores: &Stores,
        reading: &HostReading,
        harness: &dyn Harness,
    ) -> Result<Option<Marks>, ReplayError> {
        let blocks = stores
            .clickhouse
            .read_line_blocks(reading)
            .await
            .map_err(ReplayError::ReadReadings)?;
        let mut proof = Replacement::new(reading, harness);
        let mut reads = ListedReads::new(
            RawTable::Logs,
            std::slice::from_ref(&reading.closed.stream),
            &blocks,
            LISTED_BLOCKS_PER_READ,
            RAW_READ_BUDGET_BYTES,
        );
        let keep = |record: &RawRecord| reading.names(record);
        while let Some(read) = reads.next(self, stores, &keep).await? {
            for record in &read.records {
                proof.add(record);
            }
        }
        Ok(proof.finish())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use chrono::{DateTime, Utc};
    use scry_pipeline::{ClosedReading, LineFile, RawSignal, ReadingId, ReplacedReading, envelope};
    use scry_schema::{HostId, TenantId};
    use uuid::Uuid;

    use super::*;
    use crate::fixtures::{EventsHarness, transcript_record};

    const FILE: &str = "1:2";
    const PATH: &str = "/work/a.jsonl";
    const NEW: ReadingId = ReadingId::from_uuid(Uuid::from_u128(1));
    const HOST: HostId = HostId::from_uuid(Uuid::from_u128(7));

    type Change = fn(&mut RawRecord);

    /// The line `body` at byte `at`, read at second `read_at`.
    fn line(reading: Option<ReadingId>, at: u64, body: &str, read_at: i64) -> RawRecord {
        let (at, reading) = (at.to_string(), reading.map(|id| id.to_string()));
        let mut attributes = vec![
            (envelope::FILE, PATH),
            (envelope::FILE_ID, FILE),
            (envelope::OFFSET, &at),
        ];
        attributes.extend(reading.as_deref().map(|id| (envelope::READING, id)));
        let read_at = DateTime::<Utc>::from_timestamp(read_at, 0).expect("a valid time");
        let mut record = transcript_record(0, 1, read_at, body, &attributes);
        record.stream = EventsHarness::stream();
        record.host = Some(HOST);
        record
    }

    fn attributes(record: &mut RawRecord) -> &mut std::collections::BTreeMap<String, String> {
        match &mut record.signal {
            RawSignal::Log(log) => &mut log.attributes,
            RawSignal::Span(_) | RawSignal::Metric(_) => panic!("a log"),
        }
    }

    /// A file of two lines, begun at second 2, in place of the 8 bytes `file` held before.
    fn written_anew(file: LineFile) -> HostReading {
        HostReading {
            tenant_id: TenantId::from_uuid(Uuid::from_u128(1)),
            host: HOST,
            closed: ClosedReading {
                reading: NEW,
                stream: EventsHarness::stream(),
                lines: 2,
                bytes: 16,
                began_unix_nanos: 2_000_000_000,
                replaces: [ReplacedReading {
                    file,
                    reading: None,
                    end: 8,
                }]
                .into(),
            },
        }
    }

    /// How many of `old` the file replaces once its two lines are stored; `None` while it can't
    /// tell.
    fn replaced_of(reading: &HostReading, old: &[RawRecord]) -> Option<usize> {
        let harness = EventsHarness::new(1);
        let mut proof = Replacement::new(reading, &harness);
        for record in old {
            proof.add(record);
        }
        proof.add(&line(Some(NEW), 0, "a:1:new", 3));
        proof.add(&line(Some(NEW), 8, "b:1:new", 3));
        proof.finish().map(|marks| marks.added.len())
    }

    #[test]
    fn only_a_record_of_a_listed_reading_and_a_session_of_the_new_one_is_replaced() {
        let reading = written_anew(LineFile::FileId(FILE.into()));
        let old = || line(None, 0, "a:1:old", 2);
        assert_eq!(replaced_of(&reading, &[old()]), Some(1));
        assert_eq!(
            replaced_of(&reading, &[old(), old()]),
            Some(2),
            "a record stored twice"
        );

        let kept: [(&str, Change); 9] = [
            ("another tenant's", |old| {
                old.tenant_id = TenantId::from_uuid(Uuid::from_u128(2));
            }),
            ("another host's", |old| {
                old.host = Some(HostId::from_uuid(Uuid::from_u128(8)));
            }),
            ("of an unknown host", |old| old.host = None),
            ("another stream's", |old| {
                old.stream = "synthetic.transcript".parse().expect("a valid stream");
            }),
            ("another file's", |old| {
                attributes(old).insert(envelope::FILE_ID.into(), "1:3".into());
            }),
            ("of a file with no id", |old| {
                attributes(old).remove(envelope::FILE_ID);
            }),
            ("of a reading it doesn't list", |old| {
                let other = Uuid::from_u128(9).to_string();
                attributes(old).insert(envelope::READING.into(), other);
            }),
            ("past the end of what was there", |old| {
                attributes(old).insert(envelope::OFFSET.into(), "8".into());
            }),
            ("read after the file was written anew", |old| {
                *old = line(None, 0, "a:1:old", 3);
            }),
        ];
        for (case, change) in kept {
            let mut old = old();
            change(&mut old);
            assert_eq!(replaced_of(&reading, &[old]), Some(0), "a record {case}");
        }
        for body in ["c:1:old", "-:1:old", "nothing"] {
            assert_eq!(
                replaced_of(&reading, &[line(None, 0, body, 1)]),
                Some(0),
                "{body} is of no session the file still holds"
            );
        }
    }

    #[test]
    fn a_file_without_an_id_is_told_by_its_path() {
        let reading = written_anew(LineFile::Path(PathBuf::from(PATH)));
        let mut old = line(None, 0, "a:1:old", 1);
        assert_eq!(
            replaced_of(&reading, std::slice::from_ref(&old)),
            Some(0),
            "a file with an id at the same path is another one"
        );
        attributes(&mut old).remove(envelope::FILE_ID);
        assert_eq!(replaced_of(&reading, &[old]), Some(1));
    }

    #[test]
    fn a_file_with_a_line_missing_or_one_too_many_replaces_nothing() {
        let old = line(None, 0, "a:1:old", 1);
        for lines in [1, 3] {
            let mut reading = written_anew(LineFile::FileId(FILE.into()));
            reading.closed.lines = lines;
            assert_eq!(
                replaced_of(&reading, std::slice::from_ref(&old)),
                None,
                "said to hold {lines} of its 2 lines"
            );
        }
    }

    // As when an agent lost its cursors, so it read later content under the same name.
    #[test]
    fn a_reading_with_two_texts_at_one_place_is_kept_whole() {
        let reading = written_anew(LineFile::FileId(FILE.into()));
        for read_at in [1, 3] {
            let old = [
                line(None, 0, "a:1:old", 1),
                line(None, 0, "c:1:other", read_at),
                line(None, 7, "a:2:old", 1),
            ];
            assert_eq!(
                replaced_of(&reading, &old),
                Some(0),
                "the other read at {read_at}: a clock that went back may say so of the older"
            );
        }
    }

    #[test]
    fn a_second_text_that_arrives_late_takes_the_marks_of_the_first_back() {
        let reading = written_anew(LineFile::FileId(FILE.into()));
        let harness = EventsHarness::new(1);
        let mut first = line(None, 0, "a:1:old", 1);
        attributes(&mut first).insert(envelope::REPLACED.into(), NEW.to_string());
        let marks = |others: &[RawRecord]| {
            let mut proof = Replacement::new(&reading, &harness);
            let new = [
                line(Some(NEW), 0, "a:1:new", 3),
                line(Some(NEW), 8, "b:1:new", 3),
            ];
            for record in std::iter::once(&first).chain(others).chain(&new) {
                proof.add(record);
            }
            proof.finish().expect("the new content is whole")
        };

        let sessions = BTreeSet::from([EventsHarness::session("a")]);
        assert_eq!(
            marks(&[]),
            Marks {
                sessions: sessions.clone(),
                ..Marks::default()
            },
            "a marked record isn't marked again"
        );
        assert_eq!(
            marks(&[line(None, 0, "a:2:other", 1)]),
            Marks {
                removed: vec![first.raw_ref()],
                sessions,
                added: Vec::new(),
            }
        );
    }
}
