//! The poll every loop shares: run a pass, then again at once or after a wait.

use std::error::Error;
use std::time::Duration;

use chrono::NaiveDate;
use scry_schema::{CoreTable, EventId, RawRef, SessionId, TenantId, Unit};
use scry_store::{
    ClickHouseError, DrawDaysSettlePassError, DrawSessionsSettlePassError, InsertCoreError,
    PostgresError, SettleDaysError, StoreSessionsError,
};
use thiserror::Error;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tokio_util::task::AbortOnDropHandle;
use tracing::{Instrument as _, Span, debug};

use crate::link::QueueEveryDayError;

/// What a pass did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Progress {
    /// It moved a cursor: run the next pass at once.
    Advanced,
    /// It found nothing to do: wait before the next.
    Idle,
    /// It did as much as one pass may, so more may be left: wait only this long, which works a
    /// backlog off without crowding out reads.
    Behind(Duration),
}

/// A pass failed. The next pass retries it: a failed step drops what the pass had not yet
/// written, and a settle pass whose units failed to link leaves them queued, the rest linked.
/// The loop's span names its cursor or linker, so a variant carries only the operands that vary
/// within a pass.
#[derive(Debug, Error)]
pub(crate) enum PassError {
    /// A pending mutation prevented the settle pass's delete.
    #[error("cannot wait for the mutations that remove rows")]
    WaitForRowRemovals(#[source] ClickHouseError),
    #[error("cannot join the stored call copies")]
    JoinCopies(#[source] crate::counter::CopyError),
    /// Reading the source tables' heads failed.
    #[error("cannot read the source tables' heads")]
    ReadHeads(#[source] ClickHouseError),
    /// The database has no source table of the cursor's name.
    #[error("cannot find the source table")]
    MissingTable,
    /// Locking the cursor failed.
    #[error("cannot lock the cursor")]
    LockCursor(#[source] PostgresError),
    /// Reopening the cursor pair over a recreated table failed.
    #[error("cannot reopen the cursors over the recreated table")]
    ReopenCursors(#[source] PostgresError),
    /// Counting the linker's queued backfill entries failed.
    #[error("cannot count the linker's queued backfill entries")]
    CountBackfill(#[source] PostgresError),
    /// Saving the next range's plan failed.
    #[error("cannot plan the next range")]
    PlanRange(#[source] PostgresError),
    /// Shrinking the plan of a range whose read passed the read budget failed.
    #[error("cannot shrink the plan to a range that fits the read budget")]
    ShrinkPlan(#[source] PostgresError),
    /// Releasing the cursor's lock failed.
    #[error("cannot release the cursor")]
    Release(#[source] PostgresError),
    /// Marking the plan done failed.
    #[error("cannot mark the plan done")]
    Finish(#[source] PostgresError),
    /// Reading the sessions a replay is rewriting failed.
    #[error("cannot read the sessions a replay is rewriting")]
    ReadReplaying(#[source] PostgresError),
    /// Reading how far the tenants' session purges reached failed.
    #[error("cannot read how far the session purges reached")]
    ReadPurgeReach(#[source] PostgresError),
    /// Having the files written anew looked at again failed.
    #[error("cannot note the range's lines of files written anew")]
    NoteLines(#[source] PostgresError),
    /// Inserting the range's session blocks failed.
    #[error("cannot insert the range's session blocks")]
    InsertSessionBlocks(#[source] ClickHouseError),
    /// Reading the range's raw records failed.
    #[error("cannot read the range's raw records")]
    ReadRaw(#[source] ClickHouseError),
    /// Inserting the range's new rows of `table` failed.
    #[error("cannot insert the range's {table} rows")]
    InsertCore {
        /// The core table the rows belong to.
        table: CoreTable,
        /// The step of the insert that failed.
        #[source]
        source: InsertCoreError,
    },
    /// Inserting the range's record counts failed.
    #[error("cannot insert the range's record counts")]
    InsertCounts(#[source] ClickHouseError),
    /// Reading the range's core rows failed.
    #[error("cannot read the range's core rows")]
    ReadCore(#[source] ClickHouseError),
    /// Reading the sessions below `session` failed.
    #[error("cannot read the sessions below {session}")]
    ReadDescendants {
        /// The session whose descendants were read.
        session: SessionId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading the actual turns in the range's Codex traces failed.
    #[error("cannot read the turns in Codex traces of tenant {tenant_id}")]
    ReadCodexTraceTurns {
        /// The tenant whose traces were read.
        tenant_id: TenantId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading the sessions whose call lines the quota sample `sample` changes failed.
    #[error("cannot read the sessions quota sample {sample} bills")]
    ReadSampleSessions {
        /// The sample's `event_id`, of the first of its fetch's rows.
        sample: EventId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading the sessions that share a call with the range's calls of `tenant_id` failed.
    #[error("cannot read the sessions that share the calls of tenant {tenant_id}")]
    ReadCallSessions {
        /// The tenant whose calls were read.
        tenant_id: TenantId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading the sessions under the root sessions of the range's turns of `tenant_id` whose
    /// calls name those turns failed.
    #[error("cannot read the sessions whose calls name the turns of tenant {tenant_id}")]
    ReadSessionsNamingTurns {
        /// The tenant whose turns were read.
        tenant_id: TenantId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Reading the sessions of the tool calls the range's tool call facts of `tenant_id` name
    /// failed.
    #[error("cannot read the sessions of the tool calls of tenant {tenant_id}")]
    ReadToolCallSessions {
        /// The tenant whose tool calls were read.
        tenant_id: TenantId,
        /// The ClickHouse error.
        #[source]
        source: ClickHouseError,
    },
    /// Queuing the range's units failed.
    #[error("cannot queue the range's units")]
    Enqueue(#[source] PostgresError),
    /// Taking the settle passes' lock for entries, or checking the entries under it, failed.
    #[error("cannot lock the settle passes for the entries")]
    LockSettleEntries(#[source] PostgresError),
    /// Releasing the settle passes' lock after entries failed.
    #[error("cannot release the settle passes after the entries")]
    ReleaseSettleEntries(#[source] PostgresError),
    /// Reading the linker's due entries failed.
    #[error("cannot read the due entries")]
    Due(#[source] PostgresError),
    /// Postponing a failed entry failed.
    #[error("cannot postpone the failed entry")]
    Postpone(#[source] PostgresError),
    /// Linking `failed_count` of the settle pass's `due_count` units failed; the rest linked.
    #[error("cannot link {failed_count} of the {due_count} due units, the last unit {}", last_unit.id())]
    LinkUnits {
        /// The units that failed, which stay queued.
        failed_count: usize,
        /// The units the pass read.
        due_count: usize,
        /// The last unit that failed.
        last_unit: Unit,
        /// Why `last_unit` failed.
        #[source]
        last_error: LinkUnitError,
    },
    /// Queuing every day for the slow thresholds failed.
    #[error("cannot queue every day for the slow thresholds")]
    QueueEveryDay(#[source] QueueEveryDayError),
    /// Storing the slow thresholds of `failed_count` of the pass's `due_count` days failed; the
    /// rest were stored.
    #[error("cannot store the slow thresholds of {failed_count} of the {due_count} due days")]
    StoreDays {
        /// The days that failed, which stay queued.
        failed_count: usize,
        /// The days the pass read.
        due_count: usize,
        /// The last day of the last statement that failed.
        last_day: NaiveDate,
        /// Why that statement failed.
        #[source]
        last_error: StoreDaysError,
    },
}

/// Why storing one tenant's due days' slow thresholds failed; they stay queued.
#[derive(Debug, Error)]
pub(crate) enum StoreDaysError {
    /// Starting the days' statement, which draws its generation, failed.
    #[error("cannot start the days' settle pass")]
    DrawSettlePass(#[source] DrawDaysSettlePassError),
    /// Taking or releasing the settle passes' lock failed.
    #[error("cannot hold the settle passes' lock")]
    HoldSettlePasses(#[source] PostgresError),
    /// Settling the days' thresholds failed, at the step the error names.
    #[error("cannot store the days' thresholds")]
    Settle(#[source] SettleDaysError),
    /// Dequeuing a stored day failed.
    #[error("cannot dequeue a stored day")]
    Dequeue(#[source] PostgresError),
}

/// Why linking one due unit failed; it stays queued for the next pass.
#[derive(Debug, Error)]
pub(crate) enum LinkUnitError {
    #[error("cannot record the stored usage")]
    Usage(#[source] PostgresError),
    /// Reading the unit's rows failed.
    #[error("cannot read the unit's rows")]
    ReadUnit(#[source] ClickHouseError),
    /// Reading the sessions that can name the unit's turn failed.
    #[error("cannot read the sessions that can name the unit's turn")]
    ReadTurnSessions(#[source] ClickHouseError),
    /// Reading the sessions above the unit failed.
    #[error("cannot read the sessions above the unit")]
    ReadAncestors(#[source] ClickHouseError),
    /// Reading the messages before the unit's first message failed.
    #[error("cannot read the messages before the unit")]
    ReadMessagesSinceLastAssistant(#[source] ClickHouseError),
    /// Reading the earliest raw record of the sessions read from their file's start failed.
    #[error("cannot read the sessions' first records")]
    ReadSessionFirstRecords(#[source] ClickHouseError),
    /// Reading the raw lines of the unit's rows failed.
    #[error("cannot read the raw lines of the unit's rows")]
    ReadRawLines(#[source] ClickHouseError),
    /// A row's `raw_ref` names no raw line.
    #[error("no raw line where a row of the unit says it is")]
    MissingRawLine {
        /// Where the row's line should be.
        raw_ref: RawRef,
    },
    /// Inserting the unit's link batch failed.
    #[error("cannot insert the unit's link batch")]
    InsertLinks(#[source] ClickHouseError),
    /// Queuing the linked session's call lines failed.
    #[error("cannot queue the linked session's call lines")]
    EnqueueCallLines(#[source] PostgresError),
    /// Queuing the linked unit's session's facts failed.
    #[error("cannot queue the linked unit's session's facts")]
    EnqueueSessionFacts(#[source] PostgresError),
    /// Queuing the linked unit's session's steps failed.
    #[error("cannot queue the linked unit's session's steps")]
    EnqueueSessionSteps(#[source] PostgresError),
    /// A consumer that stores a session's rows took an entry that isn't a session.
    #[error("cannot store a session's rows for a unit that isn't a session")]
    NotSession,
    /// Starting the sessions' statement, which draws its generation, failed.
    #[error("cannot start the sessions' settle pass")]
    DrawSettlePass(#[source] DrawSessionsSettlePassError),
    /// Storing the sessions' rows failed, at the step the error names.
    #[error("cannot store the sessions' rows")]
    StoreSessions(#[source] StoreSessionsError),
    /// Dequeuing the linked entry failed.
    #[error("cannot dequeue the linked entry")]
    Dequeue(#[source] PostgresError),
    /// The linker panicked. As with [`Panicked`], the panic's message stays out.
    #[error("linking the unit panicked")]
    Panicked,
}

/// A pass panicked. It carries no panic message, which can quote the records the pass read;
/// the loop's debug log keeps the message.
#[derive(Debug, Error)]
#[error("the pass panicked")]
pub(crate) struct Panicked;

/// When an idle pass can run again.
#[derive(Debug)]
pub(crate) enum IdleWait {
    /// Wait for the full polling interval.
    Poll,
    /// Wake early without postponing the next poll. A closed sender leaves polling in place.
    OnChange(watch::Receiver<()>),
    /// Follow call lines when present, even after a failure. Open pages shorten the poll.
    Settle {
        open_pages: watch::Receiver<usize>,
        after: Option<watch::Receiver<()>>,
    },
}

impl IdleWait {
    /// Wake a background pass on the first open page. After a watched pass, even
    /// reconnects wait out the three seconds. Closing the last page leaves only
    /// the regular deadline and any call lines notification.
    async fn wake(&mut self, was_watched: bool, has_passed: bool) {
        match self {
            Self::Poll => {}
            Self::OnChange(changes) => {
                if has_passed && changes.changed().await.is_ok() {
                    return;
                }
            }
            Self::Settle { open_pages, after } => {
                let page = async {
                    if was_watched {
                        tokio::time::sleep(Duration::from_secs(3)).await;
                    }
                    open_pages.wait_for(|&count| count > 0).await.map(|_| ())
                };
                let followed = async {
                    if let Some(passes) = after
                        && passes.changed().await.is_ok()
                    {
                        return;
                    }
                    std::future::pending::<()>().await;
                };
                tokio::select! {
                    Ok(()) = page => return,
                    () = followed => return,
                }
            }
        }
        std::future::pending::<()>().await;
    }
}

/// Runs `pass` until `cancel` fires. Progress repeats immediately, an idle pass follows
/// `wait`, and failures and panics wait the full interval `every` even when changes arrive,
/// unless `wait` is [`IdleWait::Settle`].
/// Each pass runs in its own task, so a panic in harness code ends only that pass.
/// A cancelled pass is aborted where it stands: its cursor's
/// lock is released on a task of its own and a saved plan stays saved for the next run.
/// `report` hears how each finished pass ended: its error, or [`Panicked`].
pub(crate) async fn repeat<F, E>(
    cancel: CancellationToken,
    every: Duration,
    mut wait: IdleWait,
    pass: impl Fn() -> F,
    report: impl Fn(Result<(), &(dyn Error + 'static)>),
) where
    F: Future<Output = Result<Progress, E>> + Send + 'static,
    E: Error + Send + 'static,
{
    let mut next_poll = None;
    loop {
        let was_watched =
            matches!(&wait, IdleWait::Settle { open_pages, .. } if *open_pages.borrow() > 0);
        let mut task = AbortOnDropHandle::new(tokio::spawn(pass().instrument(Span::current())));
        let joined = tokio::select! {
            () = cancel.cancelled() => None,
            joined = &mut task => Some(joined),
        };
        let Some(joined) = joined else {
            // Wait for the abort, so the pass is dropped before the loop ends.
            task.abort();
            let _ = task.await;
            return;
        };
        let mut every = every;
        let has_passed = match joined {
            Ok(Ok(progress)) => {
                report(Ok(()));
                match progress {
                    Progress::Advanced => continue,
                    Progress::Idle => {}
                    Progress::Behind(wait) => every = wait,
                }
                true
            }
            Ok(Err(err)) => {
                debug!(error = &err as &dyn Error, "pass failed");
                report(Err(&err));
                false
            }
            Err(err) => {
                debug!(error = &err as &dyn Error, "pass panicked");
                report(Err(&Panicked));
                false
            }
        };
        // Each scan owns its poll deadline. Only a failure starts a fresh full
        // wait when a delivery interrupted the previous one.
        let poll = match next_poll {
            Some(deadline) if has_passed => tokio::time::sleep_until(deadline),
            _ => tokio::time::sleep(every),
        };
        let kept_deadline = matches!(wait, IdleWait::OnChange(_)).then(|| poll.deadline());
        tokio::select! {
            () = cancel.cancelled() => return,
            () = poll => next_poll = None,
            () = wait.wake(was_watched, has_passed) => next_poll = kept_deadline,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn runs_again_at_once_after_progress_and_stops_on_cancel() {
        let cancel = CancellationToken::new();
        let passes = Arc::new(AtomicU32::new(0));
        let (stop, counted) = (cancel.clone(), Arc::clone(&passes));
        let looped = repeat(
            cancel,
            Duration::from_secs(60),
            IdleWait::Poll,
            move || {
                // Three passes advance with no wait between them; the fourth is idle and cancels,
                // so the wait ends at once instead of after a minute.
                let n = counted.fetch_add(1, Ordering::Relaxed) + 1;
                let stop = stop.clone();
                async move {
                    if n < 4 {
                        Ok::<_, io::Error>(Progress::Advanced)
                    } else {
                        stop.cancel();
                        Ok(Progress::Idle)
                    }
                }
            },
            |_| (),
        );
        tokio::time::timeout(Duration::from_secs(1), looped)
            .await
            .expect("no wait after an advancing pass");
        assert_eq!(passes.load(Ordering::Relaxed), 4);
    }

    /// Runs a loop whose first pass ends with `first`, whose second is idle and whose third
    /// cancels and never ends, and checks that the second runs a minute, the loop's wait, after the first.
    /// Returns how each finished pass was reported to `report`, in order: the error's text, or
    /// `Ok`.
    async fn runs_the_next_pass_after_a_wait(
        first: fn() -> Result<Progress, io::Error>,
    ) -> Vec<Result<(), String>> {
        let cancel = CancellationToken::new();
        let passes = Arc::new(AtomicU32::new(0));
        let reports = Arc::new(Mutex::new(Vec::new()));
        let (stop, counted, reported) = (cancel.clone(), Arc::clone(&passes), Arc::clone(&reports));
        let looped = tokio::spawn(repeat(
            cancel,
            Duration::from_secs(60),
            IdleWait::Poll,
            move || {
                let (counted, stop) = (Arc::clone(&counted), stop.clone());
                async move {
                    match counted.fetch_add(1, Ordering::Relaxed) {
                        0 => first(),
                        1 => Ok(Progress::Idle),
                        _ => {
                            stop.cancel();
                            std::future::pending().await
                        }
                    }
                }
            },
            move |ended: Result<(), &(dyn Error + 'static)>| {
                let report = ended.map_err(ToString::to_string);
                reported.lock().expect("not poisoned").push(report);
            },
        ));
        // test-wait: the caller pauses Tokio time to check the minute boundary.
        tokio::time::sleep(Duration::from_secs(59)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 1);
        // test-wait: cross that boundary on the caller's paused clock.
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 2);
        looped.await.expect("the loop ends on cancel");
        Arc::try_unwrap(reports)
            .expect("the loop has ended")
            .into_inner()
            .expect("not poisoned")
    }

    #[tokio::test(start_paused = true)]
    async fn waits_after_a_failed_pass_and_reports_it_then_the_next_success() {
        let reports = runs_the_next_pass_after_a_wait(|| Err(io::Error::other("refused"))).await;
        assert_eq!(reports, [Err("refused".to_owned()), Ok(())]);
    }

    #[tokio::test(start_paused = true)]
    async fn waits_after_a_panicked_pass() {
        let reports = runs_the_next_pass_after_a_wait(|| panic!("a harness bug")).await;
        assert_eq!(
            reports,
            [Err("the pass panicked".to_owned()), Ok(())],
            "the panic's message stays out of the report"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn changes_wake_idle_passes_but_not_failures_and_a_closed_sender_leaves_polling() {
        let cancel = CancellationToken::new();
        let (wake, changes) = watch::channel(());
        let passes = Arc::new(AtomicU32::new(0));
        let started = Arc::clone(&passes);
        let looped = tokio::spawn(repeat(
            cancel.clone(),
            Duration::from_secs(60),
            IdleWait::OnChange(changes),
            move || {
                let is_first = started.fetch_add(1, Ordering::Relaxed) == 0;
                async move {
                    if is_first {
                        Err(io::Error::other("failed"))
                    } else {
                        Ok(Progress::Idle)
                    }
                }
            },
            |_| (),
        ));
        tokio::time::sleep(Duration::from_secs(1)).await;
        wake.send_replace(());
        tokio::time::sleep(Duration::from_secs(58)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(
            passes.load(Ordering::Relaxed),
            3,
            "the change survived the failure"
        );
        // A delivery recheck near the end of the retry's idle wait must not
        // postpone the next regular poll, even if its sender then closes.
        tokio::time::sleep(Duration::from_secs(50)).await;
        wake.send_replace(());
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 4);
        drop(wake);
        tokio::time::sleep(Duration::from_secs(7)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 4);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 5, "poll at 120 seconds");
        cancel.cancel();
        looped.await.expect("stops");
    }

    #[tokio::test(start_paused = true)]
    async fn a_loop_that_follows_another_runs_on_each_of_its_passes_and_polls_only_without_one() {
        let cancel = CancellationToken::new();
        let (passed, passes_before) = watch::channel(());
        let passes = Arc::new(AtomicU32::new(0));
        let started = Arc::clone(&passes);
        let looped = tokio::spawn(repeat(
            cancel.clone(),
            Duration::from_secs(120),
            IdleWait::Settle {
                open_pages: watch::Sender::new(0).subscribe(),
                after: Some(passes_before),
            },
            move || {
                let is_first = started.fetch_add(1, Ordering::Relaxed) == 0;
                async move {
                    if is_first {
                        Err(io::Error::other("failed"))
                    } else {
                        Ok(Progress::Idle)
                    }
                }
            },
            |_| (),
        ));
        for followed in 1..=3 {
            tokio::time::sleep(Duration::from_secs(60)).await;
            assert_eq!(passes.load(Ordering::Relaxed), followed);
            passed.send_replace(());
        }
        tokio::time::sleep(Duration::from_secs(119)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 4);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 5);
        cancel.cancel();
        looped.await.expect("stops");
    }

    #[tokio::test(start_paused = true)]
    async fn a_pass_that_is_behind_waits_only_as_long_as_it_says() {
        let cancel = CancellationToken::new();
        let passes = Arc::new(AtomicU32::new(0));
        let started = Arc::clone(&passes);
        let looped = tokio::spawn(repeat(
            cancel.clone(),
            Duration::from_secs(60),
            IdleWait::Poll,
            move || {
                let is_first = started.fetch_add(1, Ordering::Relaxed) == 0;
                async move {
                    Ok::<_, io::Error>(if is_first {
                        Progress::Behind(Duration::from_secs(15))
                    } else {
                        Progress::Idle
                    })
                }
            },
            |_| (),
        ));
        tokio::time::sleep(Duration::from_secs(14)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 1);
        tokio::time::sleep(Duration::from_secs(2)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 2);
        tokio::time::sleep(Duration::from_secs(58)).await;
        assert_eq!(passes.load(Ordering::Relaxed), 2);
        cancel.cancel();
        looped.await.expect("stops");
    }

    #[tokio::test(start_paused = true)]
    async fn cancel_drops_a_running_pass_before_the_loop_ends() {
        let cancel = CancellationToken::new();
        let held = Arc::new(());
        let (stop, shared) = (cancel.clone(), Arc::clone(&held));
        let looped = tokio::spawn(repeat(
            cancel,
            Duration::from_secs(60),
            IdleWait::Poll,
            move || {
                let held = Arc::clone(&shared);
                async move {
                    let never = std::future::pending::<Result<Progress, io::Error>>().await;
                    drop(held);
                    never
                }
            },
            |_| (),
        ));
        tokio::time::sleep(Duration::from_secs(1)).await;
        stop.cancel();
        looped.await.expect("the loop ends on cancel");
        assert_eq!(Arc::strong_count(&held), 1);
    }
}
