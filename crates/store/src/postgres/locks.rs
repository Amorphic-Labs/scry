//! The lock session: the one Postgres session that holds every session-level advisory lock a
//! [`Postgres`](super::Postgres) takes, so the pool doesn't grow with the loops.

use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::future::{Either, select};
use sqlx::Connection;
use sqlx::postgres::{PgConnectOptions, PgConnection};
use thiserror::Error;
use tokio::sync::{
    MappedMutexGuard, Mutex, MutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
    oneshot,
};

use super::PostgresError;
use crate::DatabaseName;

/// How long a lock request waits before it asks again while another session holds the key.
const RETRY_INTERVAL: Duration = Duration::from_millis(50);

/// How a lock request holds its keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LockMode {
    /// Alone.
    Exclusive,
    /// Beside other shared holders, while no one holds it alone.
    Shared,
}

impl LockMode {
    /// The statement that tries a key's lock in this mode without waiting.
    const fn try_lock_sql(self) -> &'static str {
        match self {
            Self::Exclusive => "SELECT pg_try_advisory_lock(hashtextextended($1, 0))",
            Self::Shared => "SELECT pg_try_advisory_lock_shared(hashtextextended($1, 0))",
        }
    }

    /// The statement that unlocks a key locked in this mode.
    const fn unlock_sql(self) -> &'static str {
        match self {
            Self::Exclusive => "SELECT pg_advisory_unlock(hashtextextended($1, 0))",
            Self::Shared => "SELECT pg_advisory_unlock_shared(hashtextextended($1, 0))",
        }
    }
}

/// One `Postgres`'s lock session, and each key's holders in it.
///
/// Postgres grants a session every lock it already holds, so the session alone can't keep two
/// of its holders apart: each key also has an in-process read-write lock, taken first with the
/// same mode. A request waits on it like one session waits on another, then asks the session
/// with `pg_try_advisory_lock`, which never blocks the session the other holders share, and asks
/// again every [`RETRY_INTERVAL`] while another session holds the key.
pub(crate) struct LockSession {
    database: DatabaseName,
    options: PgConnectOptions,
    slot: Mutex<Slot>,
    /// One entry per key this lock session has locked: its cursors and the fixed keys.
    keys: StdMutex<HashMap<String, Arc<RwLock<()>>>>,
    /// The lock requests waiting now, on another holder of this lock session or on another
    /// session.
    waiting: AtomicUsize,
}

// By hand: `options` holds the password.
impl fmt::Debug for LockSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LockSession")
            .field("database", &self.database)
            .field("slot", &self.slot)
            .field("waiting", &self.waiting)
            .finish_non_exhaustive()
    }
}

/// The lock session's connection while one is open, and how many have opened.
#[derive(Debug, Default)]
struct Slot {
    /// `None` until the first lock and after a failed statement, which may have ended the
    /// session and every lock on it.
    conn: Option<PgConnection>,
    /// Raised each time a session opens: a lock taken in an earlier one is gone.
    epoch: u64,
}

/// A lock request's key held in the process, in the request's mode.
#[derive(Debug)]
#[expect(dead_code, reason = "a hold is only ever dropped, which ends it")]
enum Hold {
    Exclusive(OwnedRwLockWriteGuard<()>),
    Shared(OwnedRwLockReadGuard<()>),
}

/// The session a lock was taken in has ended since, which released the lock in Postgres.
#[derive(Debug, Error)]
#[error("the advisory lock session ended, which released this lock")]
struct LockLostError;

/// The lock request's caller stopped waiting for it.
#[derive(Debug, Error)]
#[error("the lock request's caller stopped waiting")]
struct AbandonedError;

impl LockSession {
    /// A lock session for `database`, opened with `options` on first use.
    pub(crate) fn new(database: DatabaseName, options: PgConnectOptions) -> Self {
        Self {
            database,
            options,
            slot: Mutex::default(),
            keys: StdMutex::default(),
            waiting: AtomicUsize::new(0),
        }
    }

    /// The lock requests waiting now for another holder, of this lock session or another.
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn waiting(&self) -> usize {
        self.waiting.load(Ordering::Relaxed)
    }

    /// Takes `keys` in `mode`, in order, waiting while another holder has one. It runs on a
    /// task of its own that stops waiting once the caller does, so a caller that stops waiting
    /// leaves no key taken: the task drops the lock, which releases the keys it took.
    pub(crate) async fn lock(
        self: &Arc<Self>,
        keys: Vec<String>,
        mode: LockMode,
    ) -> Result<AdvisoryLock, PostgresError> {
        // Dropped with this future, which tells the task its caller stopped waiting.
        let (_caller, abandoned) = oneshot::channel::<()>();
        let session = Arc::clone(self);
        join(tokio::spawn(async move {
            session.take_keys(keys, mode, abandoned).await
        }))
        .await
    }

    async fn take_keys(
        self: Arc<Self>,
        keys: Vec<String>,
        mode: LockMode,
        mut abandoned: oneshot::Receiver<()>,
    ) -> Result<AdvisoryLock, PostgresError> {
        let mut lock = AdvisoryLock {
            session: Arc::clone(&self),
            mode,
            epoch: 0,
            held: Vec::new(),
        };
        for key in keys {
            let hold = self
                .unless_abandoned(&mut abandoned, self.hold(&key, mode))
                .await?;
            let earlier_epoch = (!lock.held.is_empty()).then_some(lock.epoch);
            lock.epoch = self
                .take_in_session(&key, mode, earlier_epoch, &mut abandoned)
                .await?;
            lock.held.push((key, hold));
        }
        Ok(lock)
    }

    /// The output of `wait`, unless the request's caller stops waiting first. Only waits stop
    /// this way: a try stopped after Postgres granted it would leave its key taken.
    async fn unless_abandoned<T>(
        &self,
        abandoned: &mut oneshot::Receiver<()>,
        wait: impl Future<Output = T>,
    ) -> Result<T, PostgresError> {
        match select(abandoned, pin!(wait)).await {
            Either::Left(_) => Err(self.error(AbandonedError)),
            Either::Right((output, _)) => Ok(output),
        }
    }

    /// Takes `key` in `mode` on the lock session, asking every [`RETRY_INTERVAL`] while another
    /// session holds it, and returns the session's epoch. `earlier_epoch` is the epoch the
    /// request's earlier keys were taken in, if any.
    async fn take_in_session(
        &self,
        key: &str,
        mode: LockMode,
        earlier_epoch: Option<u64>,
        abandoned: &mut oneshot::Receiver<()>,
    ) -> Result<u64, PostgresError> {
        if let Some(epoch) = self.try_once(key, mode, earlier_epoch).await? {
            return Ok(epoch);
        }
        let _waiting = Waiting::new(&self.waiting);
        loop {
            self.unless_abandoned(abandoned, tokio::time::sleep(RETRY_INTERVAL))
                .await?;
            if let Some(epoch) = self.try_once(key, mode, earlier_epoch).await? {
                return Ok(epoch);
            }
        }
    }

    /// One try at `key` in `mode` on the lock session: the session's epoch once granted, `None`
    /// while another session holds it. It checks that `earlier_epoch` is still the session's, and
    /// moves a request with no key yet to a new session when the open one fails.
    async fn try_once(
        &self,
        key: &str,
        mode: LockMode,
        earlier_epoch: Option<u64>,
    ) -> Result<Option<u64>, PostgresError> {
        let mut slot = self.slot.lock().await;
        // Every key of one request in one session, or an earlier key is already gone.
        if earlier_epoch.is_some_and(|epoch| slot.conn.is_none() || slot.epoch != epoch) {
            return Err(self.error(LockLostError));
        }
        // A request that holds no key yet tries once more on a new session when the open one
        // fails, as after a Postgres restart.
        let was_open = slot.conn.is_some();
        let granted = match self.ask(&mut slot, key, mode).await {
            Err(_) if was_open && earlier_epoch.is_none() => self.ask(&mut slot, key, mode).await,
            granted => granted,
        }?;
        Ok(granted.then_some(slot.epoch))
    }

    /// Asks the lock session, opened if none is, for `key` in `mode` in one statement that never
    /// waits. A failed statement drops the session, since it may have ended.
    async fn ask(&self, slot: &mut Slot, key: &str, mode: LockMode) -> Result<bool, PostgresError> {
        let conn = self.open(slot).await?;
        let granted = sqlx::query_scalar::<_, bool>(mode.try_lock_sql())
            .bind(key)
            .fetch_one(conn)
            .await;
        if granted.is_err() {
            slot.conn = None;
        }
        granted.map_err(|e| self.error(e))
    }

    /// Holds `key` in the process in `mode`, waiting while another holder of this lock session
    /// has it.
    async fn hold(&self, key: &str, mode: LockMode) -> Hold {
        let entry = Arc::clone(
            self.keys
                .lock()
                .expect("no holder panics while it holds the keys")
                .entry(key.to_owned())
                .or_default(),
        );
        match mode {
            LockMode::Exclusive => {
                Hold::Exclusive(if let Ok(hold) = Arc::clone(&entry).try_write_owned() {
                    hold
                } else {
                    let _waiting = Waiting::new(&self.waiting);
                    entry.write_owned().await
                })
            }
            LockMode::Shared => {
                Hold::Shared(if let Ok(hold) = Arc::clone(&entry).try_read_owned() {
                    hold
                } else {
                    let _waiting = Waiting::new(&self.waiting);
                    entry.read_owned().await
                })
            }
        }
    }

    /// The open session's connection, opening a new session when there is none.
    async fn open<'a>(&self, slot: &'a mut Slot) -> Result<&'a mut PgConnection, PostgresError> {
        if slot.conn.is_none() {
            let conn = PgConnection::connect_with(&self.options)
                .await
                .map_err(|e| self.error(e))?;
            slot.conn = Some(conn);
            slot.epoch += 1;
        }
        Ok(slot.conn.as_mut().expect("opened above"))
    }

    /// Unlocks `held`, taken in `mode` in session `epoch`, unless that session has ended, which
    /// released them; the process's holds end once Postgres's have.
    async fn unlock(
        &self,
        mode: LockMode,
        epoch: u64,
        held: Vec<(String, Hold)>,
    ) -> Result<(), PostgresError> {
        let mut slot = self.slot.lock().await;
        if slot.epoch != epoch {
            return Ok(());
        }
        let Some(conn) = slot.conn.as_mut() else {
            return Ok(());
        };
        for (key, _) in held.iter().rev() {
            if let Err(e) = sqlx::query(mode.unlock_sql())
                .bind(key)
                .execute(&mut *conn)
                .await
            {
                slot.conn = None;
                return Err(self.error(e));
            }
        }
        drop(slot);
        drop(held);
        Ok(())
    }

    fn error(&self, source: impl Into<Box<dyn Error + Send + Sync>>) -> PostgresError {
        PostgresError::new(&self.database, source)
    }
}

/// Counts a lock request as waiting until dropped.
struct Waiting<'a>(&'a AtomicUsize);

impl<'a> Waiting<'a> {
    fn new(waiting: &'a AtomicUsize) -> Self {
        waiting.fetch_add(1, Ordering::Relaxed);
        Self(waiting)
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Session-level advisory locks held on a `Postgres`'s lock session. Dropped unreleased, on a
/// `?` return or a panic, it unlocks them on a task of its own; [`release`](Self::release)
/// unlocks them and waits until they are.
#[derive(Debug)]
#[must_use = "the locks are held until released or dropped"]
pub(crate) struct AdvisoryLock {
    session: Arc<LockSession>,
    mode: LockMode,
    /// The session the keys were taken in.
    epoch: u64,
    /// Empty once released.
    held: Vec<(String, Hold)>,
}

impl AdvisoryLock {
    /// Claims the lock session for a statement that must run only while the locks hold: it
    /// fails when the session they were taken in has ended, and the statement fails when the
    /// session ends before it runs. Every lock request and release waits until the claim drops.
    pub(crate) async fn claim_session(
        &self,
    ) -> Result<MappedMutexGuard<'_, PgConnection>, PostgresError> {
        let slot = self.session.slot.lock().await;
        let epoch = self.epoch;
        MutexGuard::try_map(slot, |slot| {
            slot.conn.as_mut().filter(|_| slot.epoch == epoch)
        })
        .map_err(|_| self.error(LockLostError))
    }

    /// Fails unless the session the locks were taken in still answers a query, which a session
    /// Postgres ended without the client noticing doesn't: [`claim_session`](Self::claim_session)
    /// alone sees only an end the client saw.
    pub(crate) async fn check_held(&self) -> Result<(), PostgresError> {
        sqlx::query("SELECT 1")
            .execute(&mut *self.claim_session().await?)
            .await
            .map_err(|e| self.error(e))?;
        Ok(())
    }

    /// Unlocks every key of the lock.
    pub(crate) async fn release(mut self) -> Result<(), PostgresError> {
        join(tokio::spawn(self.unlock_held())).await
    }

    /// The unlock of every key the lock holds, which leaves it holding none.
    fn unlock_held(&mut self) -> impl Future<Output = Result<(), PostgresError>> + Send + 'static {
        let (session, mode, epoch, held) = (
            Arc::clone(&self.session),
            self.mode,
            self.epoch,
            std::mem::take(&mut self.held),
        );
        async move { session.unlock(mode, epoch, held).await }
    }

    pub(crate) fn error(&self, source: impl Into<Box<dyn Error + Send + Sync>>) -> PostgresError {
        self.session.error(source)
    }
}

impl Drop for AdvisoryLock {
    fn drop(&mut self) {
        if self.held.is_empty() {
            return;
        }
        // Outside a runtime the process is ending, and its session with it.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let unlock = self.unlock_held();
        runtime.spawn(async move {
            if let Err(e) = unlock.await {
                tracing::debug!(
                    error = &e as &dyn Error,
                    "dropped advisory lock not unlocked"
                );
            }
        });
    }
}

/// The output of `task`, or its panic, resumed.
async fn join<T>(task: tokio::task::JoinHandle<T>) -> T {
    task.await
        .unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
}

#[cfg(test)]
impl AdvisoryLock {
    /// A lock with no key, for unit tests of the cursor states' pure methods.
    pub(crate) fn unconnected() -> Self {
        Self {
            session: Arc::new(LockSession::new(
                DatabaseName::for_target(&crate::Target::Install),
                PgConnectOptions::new(),
            )),
            mode: LockMode::Exclusive,
            epoch: 0,
            held: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lock_session_prints_no_password() {
        let session = LockSession::new(
            DatabaseName::for_target(&crate::Target::Install),
            PgConnectOptions::new().password("synthetic-password"),
        );
        assert!(!format!("{session:?}").contains("synthetic-password"));
    }
}
