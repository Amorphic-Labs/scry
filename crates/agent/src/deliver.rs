//! Delivering tailed lines and the records sources capture: batch them, wrap, sanitize and
//! forward each batch, and advance the cursors only after the collector acknowledged it.
//!
//! While no live feed is open, a batch waits up to [`UNWATCHED_PAUSE`] after the last, so the
//! records of several seconds become one insert of each table they reach.
//!
//! One batch is in flight at a time, so each file's records reach the collector in file order
//! and a file's next batch waits for the acknowledgement of its last. The collector exports more
//! slowly than one 4 MiB request at a time delivers. Its queue's consumers may still store two
//! acknowledged batches in either order, so raw block order isn't file order.
//!
//! A batch the collector refuses for good is resent one file at a time, and a file it still
//! refuses is held, by device, inode and birth time so a rename doesn't release it and, where
//! the file system keeps birth times, a new file that reuses its inode isn't held: its cursor
//! stays, its tailer stops reading it, its lines already read wait behind the refused ones, and
//! it is retried with exponential backoff while every other file and OTLP passthrough keep
//! flowing. After the last retry the file stays held until the agent restarts, which tries
//! once more from its cursor.
//!
//! Captured records are forwarded in batches of their own. A record read from a database
//! advances its database sequence's cursor once acknowledged; a hook or live record waits in the spool
//! (`crate::spool`), and its file is deleted once acknowledged. A batch the collector refuses for
//! good is resent one record at a time, as a tailed batch is resent one file at a time, and a
//! record refused on its own stays where it is kept until the agent restarts, which sends it
//! again: only its database partition waits behind that cursor; a spooled record's
//! file stays in the spool while the spool's other records keep flowing.
//!
//! A cursor save that fails, as on a full disk, stops nothing: the acknowledged cursors stay in
//! memory and a later acknowledgement saves them again. Each failure is counted. A restart
//! meanwhile resumes from the last saved cursors and sends the lines and database records after
//! them again, which the normalizers drop as existing.
//!
//! A file written anew begins a reading ([`scry_pipeline::FileReading`]). The cursor that names it
//! is saved before its first line goes out, and once the file holds nothing past what was
//! acknowledged, one record says so ([`ClosedReading`]). If that record never arrives, the next
//! start reads the file again, as another reading.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use opentelemetry_proto::tonic::collector::logs::v1::ExportLogsServiceRequest;
use rustc_hash::{FxHashMap, FxHashSet};
use scry_pipeline::{Captured, ClosedReading, DatabaseCursor, FileFingerprint, ReadingId};
use scry_schema::StreamName;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tracing::{debug, error, info, instrument};

use crate::AgentError;
use crate::envelope::Envelope;
use crate::forward::{DEADLINE, ForwardError, Forwarder, REQUEST_CAP, within_deadline};
use crate::report::Counts;
use crate::sanitize::{Sanitized, Sanitizer};
use crate::spool;
use crate::state::CursorFile;
use crate::tail::reading::LeftFiles;
use crate::tail::{Line, is_read_whole, unix_nanos_now};

/// A batch closes at this many records or at 4 MiB of bodies, even before its timer.
const BATCH_RECORDS: usize = 1000;
/// Limit timer-driven transcript batches to four per second even when delivery is fast.
const BATCH_INTERVAL_MIN: Duration = Duration::from_millis(250);
/// A slow delivery or retry needn't delay the next batch by more than another second.
const BATCH_INTERVAL_MAX: Duration = Duration::from_secs(1);
/// After a lull, leave time for the rest of the tailers' poll.
const BURST_WAIT: Duration = Duration::from_millis(50);
/// The least time between a batch and the next while no live feed is open to show them.
const UNWATCHED_PAUSE: Duration = Duration::from_secs(5);
/// The longest pause between retries while the collector is down.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// The files held after a permanent refusal; the delivery writes it, the tailers read it.
pub(crate) type Held = FxHashSet<FileFingerprint>;

/// A captured record on its way to the collector.
#[derive(Debug)]
pub(crate) struct Queued {
    pub(crate) record: Captured,
    /// When it was received, which becomes its observed time: when `scry hook` read a hook
    /// payload, and when its source's router took any other record.
    pub(crate) observed_unix_nanos: u64,
    pub(crate) kept: Kept,
}

/// Where a queued record is kept until the collector acknowledges it, which decides what its
/// acknowledgement and a refusal for good do.
#[derive(Debug)]
pub(crate) enum Kept {
    /// In its database, behind this cursor: acknowledged, the cursor advances; refused, its
    /// sequence waits until the next start, which reads it again from its cursor.
    Database(DatabaseCursor),
    /// In this spool file: acknowledged, the file is deleted; refused, it stays for the next
    /// start.
    Spool(PathBuf),
}

/// How a held file is retried: first after `first_pause`, then after twice the last pause, at
/// most `retries_max` times.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeldRetry {
    pub(crate) first_pause: Duration,
    pub(crate) retries_max: u32,
}

impl HeldRetry {
    /// The pause before the retry that follows `refusals` refused retries.
    fn pause(self, refusals: u32) -> Duration {
        self.first_pause
            .saturating_mul(2_u32.saturating_pow(refusals))
    }
}

impl Default for HeldRetry {
    /// 1 s doubling, 10 retries: the last comes 1,023 s (about 17 minutes) after the hold.
    fn default() -> Self {
        Self {
            first_pause: Duration::from_secs(1),
            retries_max: 10,
        }
    }
}

/// A held file: retried until its retries run out, then given up until the next start.
enum Hold {
    Retrying(HeldFile),
    GivenUp,
}

/// A held file being retried: its path when held, its unacknowledged lines in file order, its
/// refused retries so far, and when it is next retried.
struct HeldFile {
    path: PathBuf,
    lines: Vec<Line>,
    refusals: u32,
    due: Instant,
}

/// The last acknowledged line of a reading that isn't closed: its file, and what closes the
/// reading if nothing follows the line.
struct ReadEnd {
    path: PathBuf,
    fingerprint: FileFingerprint,
    closed: ClosedReading,
}

/// Tailed lines or captured records waiting for delivery. A retry or the other queue's batch can
/// interrupt a wait, so both what was gathered so far and the timers survive cancellation of
/// `next_batch`.
struct Batches<T> {
    queue: mpsc::Receiver<T>,
    batch: Vec<T>,
    /// The earliest a timer may close the batch, even if its first item hasn't arrived yet.
    closes: Instant,
    /// The earliest one may close it while no live feed is open.
    closes_unwatched: Instant,
    /// The number of open live feeds ([`crate::Receiving::open_feeds`]).
    open_feeds: watch::Receiver<usize>,
    /// How long a batch gathers a burst after a lull.
    burst_wait: Duration,
    body_len: fn(&T) -> usize,
}

pub(crate) struct Delivery {
    lines: Batches<Line>,
    open_feeds: watch::Receiver<usize>,
    envelope: Arc<Envelope>,
    sanitizer: Sanitizer,
    forwarder: Forwarder,
    cursors: CursorFile,
    /// The held files; `held_sender` publishes their fingerprints to the tailers.
    holds: FxHashMap<FileFingerprint, Hold>,
    held_sender: watch::Sender<Held>,
    held_retry: HeldRetry,
    /// Refused database sequences per stream, keyed like the acknowledged cursors.
    /// `None` identifies the single sequence of an unpartitioned source.
    refused_partitions: FxHashMap<StreamName, HashSet<Option<Box<str>>>>,
    /// Whether the last cursor save failed, so a run of failures logs once.
    is_cursor_save_failing: bool,
    /// The least time between two cursor saves, each of which writes every cursor.
    save_interval: Duration,
    saved_at: Option<Instant>,
    /// When the cursors acknowledged since the last save are saved.
    save_due: Option<Instant>,
    /// The failed cursor saves and the values of each request the collector takes, counted for the
    /// agent's report.
    counts: Arc<Counts>,
    /// What closes each reading begun in this run, counting the lines the collector acknowledged,
    /// until the reading is closed.
    open_readings: FxHashMap<ReadingId, ClosedReading>,
    /// The files the tailers find without their names.
    left: mpsc::Receiver<LeftFiles>,
}

impl Delivery {
    #[expect(
        clippy::too_many_arguments,
        reason = "the agent wires each part in once, at start; a struct of them would only be \
                  unpacked here"
    )]
    pub(crate) fn new(
        lines: mpsc::Receiver<Line>,
        open_feeds: watch::Receiver<usize>,
        envelope: Arc<Envelope>,
        sanitizer: Sanitizer,
        forwarder: Forwarder,
        cursors: CursorFile,
        held_sender: watch::Sender<Held>,
        held_retry: HeldRetry,
        save_interval: Duration,
        counts: Arc<Counts>,
    ) -> Self {
        Self {
            lines: Batches::new(lines, open_feeds.clone(), BURST_WAIT, |line| {
                line.body.len()
            }),
            open_feeds,
            envelope,
            sanitizer,
            forwarder,
            cursors,
            holds: FxHashMap::default(),
            held_sender,
            held_retry,
            refused_partitions: FxHashMap::default(),
            is_cursor_save_failing: false,
            save_interval,
            saved_at: None,
            save_due: None,
            counts,
            open_readings: FxHashMap::default(),
            left: mpsc::channel(1).1,
        }
    }

    /// The delivery, noting in the cursors which files `left` says lost their names.
    pub(crate) fn hearing_of(self, left: mpsc::Receiver<LeftFiles>) -> Self {
        Self { left, ..self }
    }

    /// Delivers the tailed lines and the records on `captured` until cancelled or until every
    /// tailer and every sender of `captured` stopped. Unacknowledged lines, database records and
    /// spooled records are left for the next start, which reads them again from the cursors and
    /// the spool. Never fails, even when the cursors can't be saved.
    pub(crate) async fn run(
        mut self,
        captured: mpsc::Receiver<Queued>,
        cancel: CancellationToken,
    ) -> Result<(), AgentError> {
        tokio::select! {
            () = cancel.cancelled() => {}
            () = self.deliver(captured) => {}
        }
        if self.save_due.is_some() || self.is_cursor_save_failing {
            self.write_cursors().await;
        }
        Ok(())
    }

    async fn deliver(&mut self, captured: mpsc::Receiver<Queued>) {
        // While a feed is open, a record goes at once with whatever queued behind it.
        let mut captured = Batches::new(
            captured,
            self.open_feeds.clone(),
            Duration::ZERO,
            |queued: &Queued| queued.record.body.len(),
        );
        let (mut lines_open, mut captured_open) = (true, true);
        loop {
            if !lines_open && !captured_open {
                return;
            }
            let next_retry = self
                .holds
                .values()
                .filter_map(|hold| match hold {
                    Hold::Retrying(file) => Some(file.due),
                    Hold::GivenUp => None,
                })
                .min();
            let batch = tokio::select! {
                () = until(self.save_due) => {
                    self.write_cursors().await;
                    continue;
                }
                // Retry the held files whose pause is over.
                () = until(next_retry) => {
                    self.retry_due().await;
                    continue;
                }
                batch = captured.next_batch(), if captured_open => {
                    match batch {
                        Some(batch) => {
                            self.send_captured(batch).await;
                            captured.pause(Duration::ZERO);
                        }
                        None => captured_open = false,
                    }
                    continue;
                }
                Some(files) = self.left.recv() => {
                    self.cursors.mark_left(&files);
                    self.save_cursors().await;
                    continue;
                }
                batch = self.lines.next_batch(), if lines_open => batch,
            };
            let Some(batch) = batch else {
                lines_open = false;
                continue;
            };

            self.begin_readings(&batch).await;

            // A held file's lines wait behind its earlier ones, a given-up file's for the next
            // start, which reads them again from its cursor; the rest go now.
            let mut ready = Vec::with_capacity(batch.len());
            for line in batch {
                match self.holds.get_mut(&line.fingerprint) {
                    Some(Hold::Retrying(file)) => file.lines.push(line),
                    Some(Hold::GivenUp) => {}
                    None => ready.push(line),
                }
            }
            let started = now();
            self.send(ready).await;
            self.lines.pause(pause_after(started));
        }
    }

    /// Forwards `lines` and acknowledges them; on a permanent refusal, resends them one file at
    /// a time and holds each file still refused.
    async fn send(&mut self, lines: Vec<Line>) {
        if lines.is_empty() {
            return;
        }
        if self.forward(&lines).await.is_ok() {
            return self.acknowledge(lines).await;
        }
        // Each file under its first line's path, for the log.
        let mut files: FxHashMap<FileFingerprint, (PathBuf, Vec<Line>)> = FxHashMap::default();
        for line in lines {
            files
                .entry(line.fingerprint)
                .or_insert_with(|| (line.path.clone(), Vec::new()))
                .1
                .push(line);
        }
        for (fingerprint, (path, lines)) in files {
            match self.forward(&lines).await {
                Ok(()) => self.acknowledge(lines).await,
                Err(error) => {
                    debug!(path = %path.display(), code = ?error.code(), "tailed file held");
                    let due = now() + self.held_retry.pause(0);
                    self.hold(
                        fingerprint,
                        HeldFile {
                            path,
                            lines,
                            refusals: 0,
                            due,
                        },
                    );
                }
            }
        }
    }

    /// Retries each held file whose pause is over, once and within the deadline, so other
    /// files wait at most that long: a file the collector takes is released, one it answers
    /// with a status a retry can pass waits the same pause again, and one refused after its
    /// last retry is given up until the next start.
    async fn retry_due(&mut self) {
        let started = now();
        let due: Vec<FileFingerprint> = self
            .holds
            .iter()
            .filter(|(_, hold)| matches!(hold, Hold::Retrying(file) if file.due <= started))
            .map(|(fingerprint, _)| *fingerprint)
            .collect();
        for fingerprint in due {
            let Some(Hold::Retrying(file)) = self.holds.get(&fingerprint) else {
                continue;
            };
            let attempt = within_deadline(DEADLINE, async {
                self.request(&file.lines)
                    .await
                    .send(&self.counts, |request| self.forwarder.logs(request))
                    .await
            });
            let Err(error) = attempt.await else {
                self.release(fingerprint).await;
                continue;
            };
            let Some(Hold::Retrying(file)) = self.holds.get_mut(&fingerprint) else {
                continue;
            };
            // The pause runs from the answer, so a slow attempt doesn't shorten it.
            let answered = now();
            if error.is_retryable() {
                file.due = answered + self.held_retry.pause(file.refusals);
                continue;
            }
            file.refusals += 1;
            if file.refusals < self.held_retry.retries_max {
                file.due = answered + self.held_retry.pause(file.refusals);
                continue;
            }
            // Only the path and the status: a refused record's content never reaches a log.
            error!(
                path = %file.path.display(),
                code = ?error.code(),
                refusals = file.refusals,
                "the collector refused a tailed file for good; held until the agent restarts"
            );
            // Still held, so its tailer stays off it until the next start.
            self.holds.insert(fingerprint, Hold::GivenUp);
        }
    }

    /// Holds a refused file: its tailer stops reading it until it is released.
    fn hold(&mut self, fingerprint: FileFingerprint, file: HeldFile) {
        self.holds.insert(fingerprint, Hold::Retrying(file));
        self.held_sender.send_modify(|held| {
            held.insert(fingerprint);
        });
    }

    /// Acknowledges a held file's lines and lets its tailer read it again.
    async fn release(&mut self, fingerprint: FileFingerprint) {
        if let Some(Hold::Retrying(file)) = self.holds.remove(&fingerprint) {
            self.acknowledge(file.lines).await;
        }
        self.held_sender.send_modify(|held| {
            held.remove(&fingerprint);
        });
    }

    /// Wraps and sanitizes `lines` into one request.
    async fn request(&self, lines: &[Line]) -> Sanitized<ExportLogsServiceRequest> {
        self.sanitizer.logs(self.envelope.wrap(lines)).await
    }

    /// Wraps, sanitizes and forwards `lines`, retrying while the collector is busy, down or
    /// slow. Fails only on a refusal a retry can't pass.
    #[instrument(name = "export", skip_all, fields(line_count = lines.len()))]
    async fn forward(&self, lines: &[Line]) -> Result<(), ForwardError> {
        self.forward_request(self.request(lines).await).await
    }

    /// Forwards `sanitized`'s request, retrying while the collector is busy, down or slow, and
    /// counts its values once the collector takes it. Fails only on a refusal a retry can't pass.
    async fn forward_request(
        &self,
        sanitized: Sanitized<ExportLogsServiceRequest>,
    ) -> Result<(), ForwardError> {
        sanitized
            .send(&self.counts, async |request| {
                // Each attempt sends a copy, because a refused request is sent again.
                (|| self.forwarder.logs(request.clone()))
                    .retry(backoff())
                    .when(ForwardError::is_retryable)
                    .await
            })
            .await
    }

    fn is_blocked(&self, kept: &Kept) -> bool {
        match kept {
            Kept::Database(cursor) => self
                .refused_partitions
                .get(&cursor.stream)
                .is_some_and(|partitions| partitions.contains(&cursor.partition)),
            Kept::Spool(_) => false,
        }
    }

    /// Forwards `batch`, acknowledges its records and saves the cursors; on a permanent refusal,
    /// resends them one record at a time and leaves each record still refused and its sequence's
    /// later rows for the next start.
    #[instrument(name = "export_captured", skip_all)]
    async fn send_captured(&mut self, mut batch: Vec<Queued>) {
        batch.retain(|queued| !self.is_blocked(&queued.kept));
        if batch.is_empty() {
            return;
        }

        // Spool files are their own cursors. A spool-only batch need only retry a failed save.
        let mut needs_save = self.is_cursor_save_failing;
        if self.forward_captured(&batch).await.is_ok() {
            for queued in batch {
                needs_save |= self.acknowledge_captured(queued.kept).await;
            }
        } else {
            for queued in batch {
                // A database record behind one refused in this batch waits for the next start,
                // so its cursor never passes the refused one.
                if self.is_blocked(&queued.kept) {
                    continue;
                }
                match self.forward_captured(std::slice::from_ref(&queued)).await {
                    Ok(()) => needs_save |= self.acknowledge_captured(queued.kept).await,
                    Err(error) => self.leave_refused(queued, &error),
                }
            }
        }
        if needs_save {
            self.save_cursors().await;
        }
    }

    /// Wraps, sanitizes and forwards `batch`, retrying while the collector is busy, down or
    /// slow. Fails only on a refusal a retry can't pass.
    async fn forward_captured(&self, batch: &[Queued]) -> Result<(), ForwardError> {
        let request = self
            .sanitizer
            .logs(self.envelope.wrap_captured(batch))
            .await;
        self.forward_request(request).await
    }

    /// Advances the cursor of an acknowledged database record, or deletes the spool file of an
    /// acknowledged spooled one. Returns whether a cursor advanced.
    async fn acknowledge_captured(&mut self, kept: Kept) -> bool {
        match kept {
            Kept::Database(cursor) => {
                self.cursors.advance_database(cursor);
                true
            }
            Kept::Spool(file) => {
                spool::remove(&file).await;
                false
            }
        }
    }

    /// Leaves a record the collector refused on its own, for good, where it is kept until the
    /// next start, and counts it held.
    fn leave_refused(&mut self, queued: Queued, error: &ForwardError) {
        self.counts.count_held(1);
        let stream = &queued.record.stream;
        // Only the stream and the status: a refused record's content never reaches a log.
        error!(
            %stream,
            code = ?error.code(),
            "the collector refused a captured record for good; kept until the agent restarts"
        );
        match queued.kept {
            Kept::Database(cursor) => {
                self.refused_partitions
                    .entry(cursor.stream)
                    .or_default()
                    .insert(cursor.partition);
            }
            // The spool's reader keeps the file in its sent set, so only the next start sends
            // it again.
            Kept::Spool(_) => {}
        }
    }

    /// Saves each reading that begins in `lines`, before any of them goes out.
    async fn begin_readings(&mut self, lines: &[Line]) {
        let mut is_new = false;
        let mut checked = None;
        for line in lines {
            let Some(reading) = &line.reading else {
                continue;
            };
            if checked.replace(reading.id) == Some(reading.id) {
                continue;
            }
            if let Some(reading) = self.cursors.begin(line.start_cursor()) {
                let closed = ClosedReading {
                    reading: reading.id,
                    stream: line.stream.clone(),
                    lines: 0,
                    bytes: 0,
                    began_unix_nanos: reading.began_unix_nanos,
                    replaces: Arc::clone(&reading.replaces),
                };
                self.open_readings.insert(reading.id, closed);
                // One that lists itself is back after another tailer's took its place, and not all
                // its lines were counted. Nothing closes it: the next start reads the file again.
                for id in reading.replaces.iter().filter_map(|old| old.reading) {
                    self.open_readings.remove(&id);
                }
                is_new = true;
            }
        }
        if is_new {
            self.write_cursors().await;
        }
    }

    /// Counts the acknowledged `lines` of readings not closed yet, and returns each such reading's
    /// last one.
    fn count_open_readings(&mut self, lines: &[Line]) -> Vec<ReadEnd> {
        let mut ends: Vec<ReadEnd> = Vec::new();
        for line in lines {
            let Some(reading) = &line.reading else {
                continue;
            };
            let Some(closed) = self.open_readings.get_mut(&reading.id) else {
                continue;
            };
            closed.lines += 1;
            closed.bytes = line.end;
            ends.retain(|end| end.closed.reading != reading.id);
            ends.push(ReadEnd {
                path: line.path.clone(),
                fingerprint: line.fingerprint,
                closed: closed.clone(),
            });
        }
        ends
    }

    /// Says that a reading is complete, if its file holds nothing past it. A refused record is left
    /// for the reading's next line or the next start.
    async fn close(&mut self, end: ReadEnd) {
        let ReadEnd {
            path,
            fingerprint,
            closed,
        } = end;
        if !is_read_whole(path.clone(), fingerprint, closed.bytes).await {
            return;
        }
        let request = self.envelope.closed_reading(&closed, unix_nanos_now());
        if let Err(error) = self
            .forward_request(self.sanitizer.logs(request).await)
            .await
        {
            debug!(path = %path.display(), code = ?error.code(), "a reading's end was refused");
            return;
        }
        self.open_readings.remove(&closed.reading);
        self.cursors.close(&path, fingerprint);
        self.save_cursors().await;
    }

    /// Advances and saves the cursors of acknowledged lines, and closes each reading they end.
    async fn acknowledge(&mut self, lines: Vec<Line>) {
        let ends = self.count_open_readings(&lines);
        if self
            .cursors
            .advance(lines.into_iter().map(Line::into_cursor))
        {
            // Saved at once: a start from the truncated file's old cursor would skip lines once
            // the file outgrew it.
            self.saved_at = None;
        }
        self.save_cursors().await;
        for end in ends {
            self.close(end).await;
        }
    }

    /// Saves the cursors now, or once `save_interval` has passed since the last save. A start
    /// after a crash before then sends the lines past the saved cursors again, which the
    /// normalizers drop by their event ids.
    async fn save_cursors(&mut self) {
        let next = self.saved_at.map_or_else(now, |at| at + self.save_interval);
        self.save_due = Some(next);
        if next <= now() {
            self.write_cursors().await;
        }
    }

    /// A failed save, as on a full disk, keeps the last saved cursors and the agent running: the
    /// cursors stay in memory, and a later acknowledgement saves them again.
    async fn write_cursors(&mut self) {
        let saved = self.cursors.save().await;
        self.saved_at = Some(now());
        self.save_due = None;
        match (saved, self.is_cursor_save_failing) {
            (Ok(()), false) => {}
            (Err(_), true) => self.counts.count_cursor_save_failure(),
            (Ok(()), true) => {
                self.is_cursor_save_failing = false;
                info!("cursor saves resumed");
            }
            (Err(error), false) => {
                self.counts.count_cursor_save_failure();
                self.is_cursor_save_failing = true;
                error!(
                    error = &error as &dyn std::error::Error,
                    "cannot save the cursors; kept in memory until a later save succeeds"
                );
            }
        }
    }
}

impl<T> Batches<T> {
    fn new(
        queue: mpsc::Receiver<T>,
        open_feeds: watch::Receiver<usize>,
        burst_wait: Duration,
        body_len: fn(&T) -> usize,
    ) -> Self {
        Self {
            queue,
            batch: Vec::new(),
            closes: now(),
            closes_unwatched: now(),
            open_feeds,
            burst_wait,
            body_len,
        }
    }

    /// The next batch, or `None` once every sender stopped and what they sent has gone out.
    async fn next_batch(&mut self) -> Option<Vec<T>> {
        if self.batch.is_empty() {
            let first = self.queue.recv().await?;
            self.batch.push(first);
            self.closes = self.closes.max(now() + self.burst_wait);
        }
        let mut bytes: usize = self.batch.iter().map(self.body_len).sum();
        // `sleep_until` a past instant still waits for the runtime's next millisecond, in which a
        // batch of lines that is ready would go before a captured record.
        let closed = async {
            if self.closes > now() {
                tokio::time::sleep_until(self.closes).await;
            }
            // A feed that opens ends the longer wait.
            if self.closes_unwatched > now() {
                tokio::select! {
                    () = tokio::time::sleep_until(self.closes_unwatched) => {}
                    _ = self.open_feeds.wait_for(|&open| open > 0) => {}
                }
            }
        };
        tokio::pin!(closed);
        while self.batch.len() < BATCH_RECORDS && bytes < REQUEST_CAP {
            tokio::select! {
                // What is queued already joins the batch before a timer closes it.
                biased;
                item = self.queue.recv() => {
                    let Some(item) = item else { break };
                    bytes += (self.body_len)(&item);
                    self.batch.push(item);
                }
                () = &mut closed => break,
            }
        }
        Some(std::mem::take(&mut self.batch))
    }

    /// Keeps the timers from closing the next batch for `pause`, or [`UNWATCHED_PAUSE`] while no
    /// live feed is open.
    fn pause(&mut self, pause: Duration) {
        self.closes = now() + pause;
        self.closes_unwatched = self.closes.max(now() + UNWATCHED_PAUSE);
    }
}

/// Gives a busy collector as much time to recover as the delivery `started` took, within bounds.
/// Read after forwarding, so a retry can't use the pause up.
fn pause_after(started: Instant) -> Duration {
    started
        .elapsed()
        .clamp(BATCH_INTERVAL_MIN, BATCH_INTERVAL_MAX)
}

/// The pauses between retries while the collector is busy, down or slow: exponential, with
/// jitter, at most [`MAX_BACKOFF`] apart, without end.
pub(crate) fn backoff() -> ExponentialBuilder {
    ExponentialBuilder::default()
        .with_max_delay(MAX_BACKOFF)
        .with_jitter()
        .without_max_times()
}

/// Waits until `due`, for ever without one.
async fn until(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

fn now() -> Instant {
    #[expect(
        clippy::disallowed_methods,
        reason = "the batch wait and a held file's retry timer, which no record or id depends on"
    )]
    Instant::now()
}

#[cfg(test)]
mod tests {
    use super::*;
    use scry_pipeline::FileContext;

    fn line(start: u64) -> Line {
        Line {
            stream: "test.transcript".parse().expect("valid"),
            path: "session.jsonl".into(),
            fingerprint: FileFingerprint {
                device: 1,
                inode: 2,
                birth_unix_nanos: None,
            },
            number: 1,
            start,
            end: start + 2,
            body: vec![b'x'],
            context: FileContext::default(),
            reading: None,
            read_at_unix_nanos: 1,
        }
    }

    /// The batches of `lines` while a feed is open.
    fn watched(lines: mpsc::Receiver<Line>) -> Batches<Line> {
        batches(lines, &watch::Sender::new(1))
    }

    fn batches(lines: mpsc::Receiver<Line>, open_feeds: &watch::Sender<usize>) -> Batches<Line> {
        Batches::new(lines, open_feeds.subscribe(), BURST_WAIT, |line| {
            line.body.len()
        })
    }

    #[tokio::test(start_paused = true)]
    async fn a_burst_waits_50_ms_after_a_lull_and_one_second_after_a_slow_delivery() {
        let (send, lines) = mpsc::channel(2);
        let mut batches = watched(lines);
        for start in [0, 6] {
            let first = now();
            send.try_send(line(start)).expect("room");
            // A captured record interrupts the wait. The next line joins the first without
            // restarting its timer.
            assert!(
                tokio::time::timeout(Duration::from_millis(30), batches.next_batch())
                    .await
                    .is_err()
            );
            send.try_send(line(start + 2)).expect("room");
            let burst = batches.next_batch().await.expect("two lines");
            assert_eq!(
                burst.iter().map(|l| l.start).collect::<Vec<_>>(),
                [start, start + 2]
            );
            assert_eq!(first.elapsed(), Duration::from_millis(50));

            send.try_send(line(start + 4)).expect("room");
            // The second batch is already waiting when the first succeeds on a late retry.
            let started = now();
            tokio::time::sleep(Duration::from_secs(2)).await;
            batches.pause(pause_after(started));
            let sent = now();
            let next = batches.next_batch().await.expect("one line");
            assert_eq!(next.len(), 1);
            assert_eq!(next[0].start, start + 4);
            assert_eq!(sent.elapsed(), Duration::from_secs(1));
            batches.pause(pause_after(now()));
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn the_pause_between_small_batches_tracks_the_last_delivery_time() {
        let (send, lines) = mpsc::channel(2);
        let mut batches = watched(lines);
        send.try_send(line(0)).expect("room");
        batches.next_batch().await.expect("first batch");

        for (offset, delivery_ms, pause_ms) in [(2, 10, 250), (6, 600, 600), (10, 20, 250)] {
            let started = now();
            send.try_send(line(offset)).expect("room");
            tokio::time::sleep(Duration::from_millis(delivery_ms)).await;
            batches.pause(pause_after(started));
            let finished = now();
            // An interruption must keep both the pending line and the original deadline.
            assert!(
                tokio::time::timeout(Duration::from_millis(100), batches.next_batch())
                    .await
                    .is_err()
            );
            send.try_send(line(offset + 2)).expect("room");
            let batch = batches.next_batch().await.expect("next batch");
            assert_eq!(finished.elapsed(), Duration::from_millis(pause_ms));
            assert_eq!(
                batch.iter().map(|l| l.start).collect::<Vec<_>>(),
                [offset, offset + 2]
            );
        }
    }

    #[tokio::test]
    async fn with_a_feed_open_a_queue_that_waits_for_no_burst_goes_in_one_poll() {
        let (send, lines) = mpsc::channel(2);
        let open_feeds = watch::Sender::new(1);
        let mut batches = Batches::new(
            lines,
            open_feeds.subscribe(),
            Duration::ZERO,
            |line: &Line| line.body.len(),
        );
        batches.pause(Duration::ZERO);
        for start in [0, 2] {
            send.try_send(line(start)).expect("room");
        }
        let batch = tokio::time::timeout(Duration::ZERO, batches.next_batch()).await;
        assert_eq!(batch.expect("ready").expect("two lines").len(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn with_no_feed_open_a_batch_waits_5_s_after_the_last_until_one_opens() {
        let (send, lines) = mpsc::channel(2);
        let open_feeds = watch::Sender::new(0);
        let mut batches = batches(lines, &open_feeds);
        let mut starts = (0..).step_by(2);
        let mut send_line = || {
            let start = starts.next().expect("endless");
            send.try_send(line(start)).expect("room");
        };

        // The first after a lull goes at once.
        let first = now();
        send_line();
        assert_eq!(batches.next_batch().await.expect("a line").len(), 1);
        assert_eq!(first.elapsed(), BURST_WAIT);

        // Lines seconds apart then share a batch.
        batches.pause(BATCH_INTERVAL_MIN);
        let sent = now();
        send_line();
        assert!(
            tokio::time::timeout(Duration::from_secs(4), batches.next_batch())
                .await
                .is_err()
        );
        send_line();
        assert_eq!(batches.next_batch().await.expect("two lines").len(), 2);
        assert_eq!(sent.elapsed(), UNWATCHED_PAUSE);

        // A feed that opens ends the wait, though not the shorter pause.
        batches.pause(BATCH_INTERVAL_MIN);
        let sent = now();
        send_line();
        open_feeds.send_replace(1);
        assert_eq!(batches.next_batch().await.expect("a line").len(), 1);
        assert_eq!(sent.elapsed(), BATCH_INTERVAL_MIN);

        // Once it closes, the next batch waits again.
        open_feeds.send_replace(0);
        batches.pause(BATCH_INTERVAL_MIN);
        let sent = now();
        send_line();
        batches.next_batch().await.expect("a line");
        assert_eq!(sent.elapsed(), UNWATCHED_PAUSE);
    }

    #[tokio::test(start_paused = true)]
    async fn full_batches_and_the_last_line_bypass_the_pause() {
        let (send, lines) = mpsc::channel(BATCH_RECORDS);
        let mut batches = watched(lines);
        for offset in 0..BATCH_RECORDS {
            send.try_send(line(offset as u64 * 2)).expect("room");
        }
        let started = now();
        batches.pause(pause_after(started));
        let full = batches.next_batch().await.expect("full batch");
        assert_eq!(full.len(), BATCH_RECORDS);
        batches.pause(pause_after(now()));
        send.try_send(line(BATCH_RECORDS as u64 * 2)).expect("room");
        drop(send);
        let last = batches.next_batch().await.expect("last batch");
        assert_eq!(last.len(), 1);
        assert!(batches.next_batch().await.is_none());
        assert_eq!(started.elapsed(), Duration::ZERO);
    }
}
