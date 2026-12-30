//! The re-price after a price edit: the session facts and steps hold costs priced when they were
//! stored, so after `POST /prices` or `POST /model-aliases` a loop re-prices them, storing again,
//! with the consumers' startup bulk, every session priced at an older price catalog.

use std::sync::Arc;
use std::time::Duration;

use scry_store::ClickHouseError;
use thiserror::Error;
use tokio::sync::{Notify, broadcast};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing::{Instrument as _, info_span};

use crate::failures::LoopKey;
use crate::link::{LinkConsumer, StoreBulkError};
use crate::live::LiveEvent;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::{App, Stores};

/// How long the loop waits after a pass, so edits made one after another share the next one.
const REPRICE_WAIT: Duration = Duration::from_secs(15);

/// Starts the loop that runs each re-price pass a price or model-alias edit marks pending in
/// `app`, telling `live` after each that stores any session, and waits [`REPRICE_WAIT`] after each.
pub(crate) fn spawn(
    app: &Arc<App>,
    live: &broadcast::Sender<LiveEvent>,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let (app, failures) = (Arc::clone(app), Arc::clone(&app.failures));
    let live = live.clone();
    tracker.spawn(
        repeat(
            cancel.clone(),
            REPRICE_WAIT,
            IdleWait::Poll,
            move || {
                let (app, live) = (Arc::clone(&app), live.clone());
                async move { app.pending_reprice.run(&app.stores, &live).await }
            },
            move |ended| failures.record_now(&LoopKey::Reprice, ended),
        )
        .instrument(info_span!("reprice")),
    );
}

/// Whether a re-price pass is pending: a price or model-alias edit marks one, and the loop takes
/// it when its pass starts.
#[derive(Debug, Default)]
pub(crate) struct PendingReprice(Notify);

impl PendingReprice {
    /// Marks a pass pending after an edit commits, so the loop runs once more, after the pass it
    /// may be running.
    pub(crate) fn mark(&self) {
        // One pending pass however many edits come during a pass: the next pass lists every
        // session priced at any older catalog.
        self.0.notify_one();
    }

    /// Waits for a pending pass, then reloads the price dictionaries and stores again every
    /// session whose facts or steps were priced at another catalog than they now hold, and sends
    /// `live` a resync once it stored any, failed or not, since any open page may show a stored
    /// cost. A session that fails holds back no other; a failed pass marks another pending, so the
    /// loop's next pass retries it.
    pub(crate) async fn run(
        &self,
        stores: &Stores,
        live: &broadcast::Sender<LiveEvent>,
    ) -> Result<Progress, RepriceError> {
        self.0.notified().await;
        let mut stored_count = 0;
        let repriced = async {
            // The dictionaries otherwise serve the old catalog for up to their lifetime.
            stores
                .clickhouse
                .reload_price_dictionaries()
                .await
                .map_err(RepriceError::ReloadPrices)?;
            // A consumer that fails leaves the others' sessions to store, and the first failure
            // fails the pass.
            let mut ended = Ok(());
            for consumer in LinkConsumer::core()
                .into_iter()
                .filter(LinkConsumer::can_go_stale)
            {
                let bulk = consumer.store_in_bulk(stores).await;
                stored_count += bulk.stored_count;
                ended = ended.and(bulk.ended.map_err(RepriceError::Store));
            }
            ended
        }
        .await;
        // A retry stores none of the sessions this pass stored, so it would not announce them.
        if stored_count > 0 {
            // No subscriber is fine: the event is only for live views.
            let _ = live.send(LiveEvent::Resync);
        }
        if repriced.is_err() {
            self.mark();
        }
        // Advanced, so a mark made during the pass starts the next one at once.
        repriced.map(|()| Progress::Advanced)
    }
}

/// A re-price pass failed, at the step the variant names.
#[derive(Debug, Error)]
pub(crate) enum RepriceError {
    /// Reloading the price dictionaries failed.
    #[error("cannot reload the price dictionaries")]
    ReloadPrices(#[source] ClickHouseError),
    /// Storing the stale sessions failed.
    #[error("cannot store the sessions priced at an older catalog")]
    Store(#[source] StoreBulkError),
}
