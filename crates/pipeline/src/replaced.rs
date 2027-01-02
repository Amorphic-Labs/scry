//! Which stored records a file that was written anew replaced, proved from what is stored.
//!
//! The rule: a record is replaced when a [`ClosedReading`] of its host lists the reading it belongs
//! to and an end after it, the agent read it before the new reading began, every line of the new
//! reading is stored, and the new reading holds lines of the record's session. Every other record
//! stays, and so does every record of a listed reading whose name stood for two contents. The records
//! may arrive in any order and more than once: one that shows an earlier look wrong takes its marks
//! back.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};

use scry_schema::{HostId, RawRef, SessionId, TenantId};

use crate::{
    ClosedReading, Harness, LineFile, RawRecord, RawSignal, ReadingId, RuleName, SkipRule,
    SkippedRecord, envelope, record_session,
};

/// What a replaced record is counted under.
pub const REPLACED_RULE: SkipRule = SkipRule {
    name: RuleName::new("replaced"),
    source: "the agent's record that the file was written anew (`ClosedReading`)",
    record: SkippedRecord::SkippedKind,
};

/// A [`ClosedReading`] with the host that sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostReading {
    /// The data owner.
    pub tenant_id: TenantId,
    /// The host whose agent read the file.
    pub host: HostId,
    /// What the agent said.
    pub closed: ClosedReading,
}

impl HostReading {
    /// Whether `record` is a line of the reading or of one it lists, which [`Replacement::add`]
    /// takes.
    pub fn names(&self, record: &RawRecord) -> bool {
        self.holds(record) || self.lists(record).is_some()
    }

    /// Whether `record` is one of the lines the reading was closed with.
    fn holds(&self, record: &RawRecord) -> bool {
        self.line_of(record).is_some_and(|line| {
            line.reading == Some(self.closed.reading.to_string().as_str())
                && line.offset < self.closed.bytes
        })
    }

    /// The place in the list of the earlier reading `record` belongs to by its name.
    fn lists(&self, record: &RawRecord) -> Option<usize> {
        let line = self.line_of(record)?;
        self.closed.replaces.iter().position(|earlier| {
            line.offset < earlier.end
                && line.reading == earlier.reading.map(|id| id.to_string()).as_deref()
                && match &earlier.file {
                    LineFile::FileId(id) => line.file_id == Some(id),
                    LineFile::Path(path) => {
                        line.file_id.is_none()
                            && path.to_str().is_some_and(|p| line.path == Some(p))
                    }
                }
        })
    }

    /// The [`RawRecord::line_key`] of the new reading's lines and where it ended, then those of each
    /// listed reading. A record of another file can have one of them too.
    pub fn line_keys(&self) -> impl Iterator<Item = (Box<str>, u64)> {
        let key = |reading: ReadingId| reading.to_string().into_boxed_str();
        let closed = &self.closed;
        std::iter::once((key(closed.reading), closed.bytes)).chain(closed.replaces.iter().map(
            move |earlier| {
                let name = match (earlier.reading, &earlier.file) {
                    (Some(reading), _) => key(reading),
                    (None, LineFile::FileId(id)) => id.clone(),
                    (None, LineFile::Path(path)) => path.to_string_lossy().into(),
                };
                (name, earlier.end)
            },
        ))
    }

    /// `record` as a line of a file on the reading's host and stream.
    fn line_of<'r>(&self, record: &'r RawRecord) -> Option<Line<'r>> {
        let RawSignal::Log(log) = &record.signal else {
            return None;
        };
        if record.tenant_id != self.tenant_id
            || record.host != Some(self.host)
            || record.stream != self.closed.stream
        {
            return None;
        }
        let attribute = |key| log.attributes.get(key).map(String::as_str);
        Some(Line {
            offset: record.file_offset()?,
            file_id: attribute(envelope::FILE_ID),
            path: attribute(envelope::FILE),
            reading: attribute(envelope::READING),
        })
    }
}

/// A file's line as its record names it.
struct Line<'r> {
    offset: u64,
    file_id: Option<&'r str>,
    path: Option<&'r str>,
    reading: Option<&'r str>,
}

/// The proof of what one [`HostReading`] replaced, built from every stored line of the files it
/// names, in any order.
pub struct Replacement<'r> {
    reading: &'r HostReading,
    harness: &'r dyn Harness,
    /// Where the new reading's stored lines start.
    lines: BTreeSet<u64>,
    sessions: BTreeSet<SessionId>,
    /// The stored records of each listed reading.
    earlier: Box<[Earlier]>,
}

/// The stored records of one listed reading.
#[derive(Default)]
struct Earlier {
    /// Each record that names a session, with the session.
    records: Vec<(SessionId, EarlierRecord)>,
    /// A hash of the text at each place.
    texts: BTreeMap<u64, u64>,
    /// Whether two texts stood at one place: an agent that lost its cursors gave two contents one
    /// name, and the first lines they don't share start at the same byte. Its clock may have gone
    /// back too, so no time tells which content was replaced, and none of the reading's records is.
    is_ambiguous: bool,
}

/// A stored record of a listed reading.
struct EarlierRecord {
    raw_ref: RawRef,
    /// The reading it was marked as replaced by; `None` while it isn't marked.
    marked_by: Option<Box<str>>,
    /// The sessions whose rows it gives.
    sessions: BTreeSet<SessionId>,
}

/// What the stored lines of a file written anew change in the marks of its earlier records
/// ([`envelope::REPLACED`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// The replaced records not marked yet.
    pub added: Vec<RawRef>,
    /// The records this reading marked before a later arrival showed that they may still count.
    pub removed: Vec<RawRef>,
    /// The sessions whose rows the records give, also of those that an earlier look marked: it may
    /// have ended before it said so.
    pub sessions: BTreeSet<SessionId>,
}

impl<'r> Replacement<'r> {
    /// The proof of what `reading`, of a file of `harness`, replaced.
    pub fn new(reading: &'r HostReading, harness: &'r dyn Harness) -> Self {
        Self {
            reading,
            harness,
            lines: BTreeSet::new(),
            sessions: BTreeSet::new(),
            earlier: (reading.closed.replaces.iter())
                .map(|_| Earlier::default())
                .collect(),
        }
    }

    /// Notes what `record` shows, if it is a line of the new reading or of a listed one.
    pub fn add(&mut self, record: &RawRecord) {
        let (RawSignal::Log(log), Some(offset)) = (&record.signal, record.file_offset()) else {
            return;
        };
        if self.reading.holds(record) {
            self.lines.insert(offset);
            self.sessions.extend(record_session(self.harness, record));
            return;
        }
        let Some(earlier) = self.reading.lists(record) else {
            return;
        };
        let earlier = &mut self.earlier[earlier];
        let mut hasher = DefaultHasher::new();
        log.body.hash(&mut hasher);
        let text = hasher.finish();
        earlier.is_ambiguous |= *earlier.texts.entry(offset).or_insert(text) != text;
        let read_at = log.timestamp.timestamp_nanos_opt();
        let began = self.reading.closed.began_unix_nanos;
        if !read_at.is_some_and(|at| u64::try_from(at).is_ok_and(|at| at <= began)) {
            return;
        }
        let Some(session) = record_session(self.harness, record) else {
            return;
        };
        let stored = EarlierRecord {
            raw_ref: record.raw_ref(),
            marked_by: log
                .attributes
                .get(envelope::REPLACED)
                .map(|id| id.as_str().into()),
            sessions: std::iter::once(session)
                .chain(self.harness.call_holder(record))
                .collect(),
        };
        earlier.records.push((session, stored));
    }

    /// What changes, once every line of the new reading is stored; `None` before.
    pub fn finish(self) -> Option<Marks> {
        let count = u64::try_from(self.lines.len()).ok()?;
        if count != self.reading.closed.lines {
            return None;
        }
        let own = self.reading.closed.reading.to_string();
        let mut marks = Marks::default();
        for earlier in self.earlier {
            for (session, record) in earlier.records {
                if !self.sessions.contains(&session) {
                    continue;
                }
                let is_own = record.marked_by.as_deref() == Some(&*own);
                match (earlier.is_ambiguous, record.marked_by) {
                    (false, None) => marks.added.push(record.raw_ref),
                    (false, Some(_)) if !is_own => continue,
                    (true, _) if is_own => marks.removed.push(record.raw_ref),
                    _ => {}
                }
                marks.sessions.extend(record.sessions);
            }
        }
        Some(marks)
    }
}

impl RawRecord {
    /// Whether a later reading of the record's file replaced it, as its mark says. Such a record
    /// stays stored and counts nowhere.
    pub fn is_replaced(&self) -> bool {
        matches!(&self.signal, RawSignal::Log(log) if log.attributes.contains_key(envelope::REPLACED))
    }

    /// The `scry.reading` of a file line; `None` in a file's first reading.
    pub(crate) fn reading(&self) -> Option<&str> {
        let RawSignal::Log(log) = &self.signal else {
            return None;
        };
        log.attributes.get(envelope::READING).map(String::as_str)
    }

    /// What a [`HostReading`] can name the record's line by ([`HostReading::line_keys`]): the
    /// reading it belongs to, or in a file's first reading the file, with the line's offset. `None`
    /// for a record that isn't a file's line.
    pub fn line_key(&self) -> Option<(&str, u64)> {
        let RawSignal::Log(log) = &self.signal else {
            return None;
        };
        let key = LINE_KEYS
            .into_iter()
            .find_map(|key| log.attributes.get(key))?;
        Some((key, self.file_offset()?))
    }
}

/// The attributes that name a line's reading or file, the first one present deciding
/// ([`RawRecord::line_key`]).
pub const LINE_KEYS: [&str; 3] = [envelope::READING, envelope::FILE_ID, envelope::FILE];
