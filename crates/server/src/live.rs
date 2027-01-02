//! `GET /api/v0/live`: the live feed, server-sent events of [`LiveEvent`].
//!
//! The loops send their events on a broadcast channel; [`record`] gives each one an id and keeps
//! the newest [`RECENT_EVENTS`], so a feed that reconnects with the id of the last event it
//! received gets the ones it missed.

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::IntoResponse;
use axum::response::sse::{Event, Sse};
use scry_schema::{SessionId, TenantId};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{broadcast, watch};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;
use tokio_stream::{Stream, StreamExt as _};
use tokio_util::task::TaskTracker;
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::api::Params;
use crate::caller::Caller;
use crate::monitors::Alert;
use crate::{App, Problem, ProblemKind};

/// One live event. Each SSE event's data is one of these; `kind` names the variant.
#[derive(Clone, Debug, PartialEq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum LiveEvent {
    /// A normalize range finished. `/api/v0/pipeline/lag` shows every caller the install's
    /// running cursors, so every unfiltered feed carries it.
    NormalizerProgress(NormalizerProgress),
    // The alert nests under its own key, so its state's `kind` never meets the tag.
    /// One of a monitor's alerts started or stopped firing.
    Alert {
        /// The tenant that holds the monitor, the only one whose callers' feeds carry the alert:
        /// an install monitor's is the operator, as `/api/v0/monitors` shows it.
        #[serde(skip)]
        tenant_id: TenantId,
        /// The alert's new state, always `firing` or `resolved`.
        alert: Alert,
    },
    /// Rows a session's page reads changed.
    SessionChanged(SessionChange),
    /// A live session changed state, before the collector necessarily took the record.
    StateChanged {
        #[serde(skip)]
        tenant_id: TenantId,
        /// All changes to the same snapshot share its number.
        number: u64,
        #[schema(value_type = String)]
        session_id: SessionId,
        #[schema(value_type = String)]
        root_id: SessionId,
        state: crate::states::DisplayState,
    },
    /// A heartbeat sent every two seconds without an id or replay entry.
    Tick,
    /// Read everything again: the feed lost events this subscriber didn't receive, or a re-price
    /// changed stored costs.
    Resync,
}

/// A normalize range finished: the cursor moved to `done_hi`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct NormalizerProgress {
    /// The normalizer's id.
    pub(crate) normalizer: String,
    /// The raw table it reads.
    pub(crate) raw_table: String,
    /// The last block done.
    pub(crate) done_hi: u64,
}

/// What changed of a session: the page reads that part again, and nothing else. It never holds
/// the session's content, which the page reads through the content's own endpoints.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct SessionChange {
    /// The session's tenant, the only one whose callers' feeds carry the change.
    #[serde(skip)]
    pub(crate) tenant_id: TenantId,
    /// The session's `event_id`.
    #[schema(value_type = String)]
    pub(crate) session_id: SessionId,
    /// The part that changed; `part` names it.
    #[serde(flatten)]
    pub(crate) part: SessionPart,
}

/// A part of a session its page reads apart from the others, with what the page needs to read it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "part", rename_all = "snake_case")]
pub(crate) enum SessionPart {
    /// Its messages, which a normalize pass writes.
    Transcript {
        /// The `page_token` from which the transcript reads every message the change wrote: no
        /// message before it changed. A message's `position` and this token sort as strings in
        /// thread order.
        from: String,
    },
    /// Its stored facts, the summary its tree reads too: stored at its settle, and changed by a
    /// replay starting or ending.
    Facts {
        /// The root of the session's tree, so every page of the tree follows the change; null
        /// when it wasn't read, at a replay's start, for a session the backfill cursor queued or
        /// after a failed lookup, when only the session's own page follows it.
        #[schema(value_type = Option<String>, required = true)]
        tree_id: Option<SessionId>,
    },
    /// Its timeline steps, stored at its settle.
    Steps,
    /// Its priced call lines, which its turns' costs read.
    Costs,
}

/// The events kept for feeds that reconnect, about 7 minutes of a busy install's.
const RECENT_EVENTS: usize = 4096;

/// A live event's SSE id, `<run>.<seq>`: the run of ids of the process that sent it, and its
/// number in that run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct FeedEventId {
    run: u64,
    seq: u64,
}

impl fmt::Display for FeedEventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x}.{}", self.run, self.seq)
    }
}

impl FromStr for FeedEventId {
    type Err = ParseFeedEventIdError;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        let (run, seq) = id.split_once('.').ok_or(ParseFeedEventIdError)?;
        Ok(Self {
            run: u64::from_str_radix(run, 16).map_err(|_| ParseFeedEventIdError)?,
            seq: seq.parse().map_err(|_| ParseFeedEventIdError)?,
        })
    }
}

impl TryFrom<String> for FeedEventId {
    type Error = ParseFeedEventIdError;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        id.parse()
    }
}

/// A live event id that isn't `<run>.<seq>`, so no server sent it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
#[error("cannot parse a live event id")]
pub(crate) struct ParseFeedEventIdError;

/// One event with its place in this process's feed.
#[derive(Clone, Debug)]
struct Stamped {
    /// The number of its id: its own for a kept event, the newest kept event's for the resync a
    /// subscription starts with, so the feed resumes after that event; none for a resync sent to
    /// a subscriber that fell behind, which keeps the id it had.
    seq: Option<u64>,
    event: Arc<LiveEvent>,
}

impl Stamped {
    /// A resync for one subscriber, with no id.
    fn resync() -> Self {
        Self {
            seq: None,
            event: Arc::new(LiveEvent::Resync),
        }
    }
}

/// The feed every subscriber reads: the newest events and the channel of the next.
pub(crate) struct LiveFeed {
    /// This process's run of ids, so an id from before a restart reads as stale.
    run: u64,
    recent: Mutex<Recent>,
}

/// The newest events, and the channel of the next, held together so a subscriber's backlog and
/// stream meet.
struct Recent {
    /// The newest events, oldest first.
    events: VecDeque<Stamped>,
    /// The number of the newest event; 0 before the first.
    newest: u64,
    /// The channel of the next events; dropped once the loops' senders are, which ends every feed.
    sender: Option<broadcast::Sender<Stamped>>,
}

impl Recent {
    /// The kept events after the one numbered `seq`; none when one after it is no longer kept,
    /// or when this run hasn't sent it yet.
    fn after(&self, seq: u64) -> Option<impl Iterator<Item = &Stamped>> {
        // The kept events are numbered `kept_after + 1..=newest`.
        let kept_after = self.newest - self.events.len() as u64;
        (kept_after..=self.newest).contains(&seq).then(|| {
            self.events
                .iter()
                .filter(move |stamped| stamped.seq.is_some_and(|kept| kept > seq))
        })
    }
}

/// Starts numbering and keeping the events `capacity`'s channel carries, under `tracker`: the
/// loops' live channel, and the feed of its events, which ends once every sender is gone.
pub(crate) fn spawn_feed(
    capacity: usize,
    tracker: &TaskTracker,
    cancel: &tokio_util::sync::CancellationToken,
    deleted: &scry_pipeline::DeletedSessions,
) -> (broadcast::Sender<LiveEvent>, Arc<LiveFeed>) {
    let (sender, events) = broadcast::channel(capacity);
    let (feed, recorder) = record(events, capacity);
    let stop = cancel.clone();
    let mut changes = deleted.subscribe();
    let history = Arc::clone(&feed);
    tracker.spawn(async move {
        tokio::pin!(recorder);
        loop {
            tokio::select! {
                () = stop.cancelled() => break,
                () = &mut recorder => break,
                changed = changes.changed() => {
                    if changed.is_err() { break; }
                    // The retained state changes may include command text. Every client
                    // can read the current snapshot again, including one reconnecting.
                    history.lock().events.clear();
                    history.push(LiveEvent::Resync);
                }
            }
        }
        history.lock().sender = None;
    });
    (sender, feed)
}

/// The feed of `events`, and the future that numbers and keeps them; the future ends once every
/// sender of `events` is gone, which ends every feed.
pub(crate) fn record(
    mut events: broadcast::Receiver<LiveEvent>,
    capacity: usize,
) -> (Arc<LiveFeed>, impl Future<Output = ()>) {
    let feed = Arc::new(LiveFeed {
        run: new_run_id(),
        recent: Mutex::new(Recent {
            events: VecDeque::with_capacity(RECENT_EVENTS),
            newest: 0,
            sender: Some(broadcast::channel(capacity).0),
        }),
    });
    let recorder = {
        let feed = Arc::clone(&feed);
        async move {
            loop {
                let event = match events.recv().await {
                    Ok(event) => event,
                    // Every feed may have missed what the recorder did.
                    Err(broadcast::error::RecvError::Lagged(_)) => LiveEvent::Resync,
                    Err(broadcast::error::RecvError::Closed) => break,
                };
                feed.push(event);
            }
            feed.lock().sender = None;
        }
    };
    (feed, recorder)
}

/// A process's run of event ids, drawn at the edge (crates/STYLE.md Data 6).
#[expect(
    clippy::disallowed_methods,
    reason = "each start of the server begins a new run of ids"
)]
fn new_run_id() -> u64 {
    Uuid::new_v4().as_u64_pair().0
}

impl LiveFeed {
    fn lock(&self) -> MutexGuard<'_, Recent> {
        self.recent.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Numbers `event`, keeps it and sends it, under the lock subscribers take.
    fn push(&self, event: LiveEvent) {
        let mut recent = self.lock();
        recent.newest += 1;
        let stamped = Stamped {
            seq: Some(recent.newest),
            event: Arc::new(event),
        };
        if recent.events.len() == RECENT_EVENTS {
            recent.events.pop_front();
        }
        recent.events.push_back(stamped.clone());
        if let Some(sender) = &recent.sender {
            // No subscriber is fine: the events are only for live views.
            let _ = sender.send(stamped);
        }
    }

    /// The events after the one `last` names: those still kept, then each new one. A `last` this
    /// run didn't send, or one older than every kept event, starts with a resync carrying the
    /// newest event's id; none starts at the next event. A subscriber that falls more than the
    /// channel's capacity behind gets a resync. Once the loops are gone, the events end after the
    /// kept ones.
    fn subscribe(&self, last: Option<FeedEventId>) -> impl Stream<Item = Stamped> + use<> {
        let recent = self.lock();
        let receiver = recent
            .sender
            .as_ref()
            .map_or_else(|| broadcast::channel(1).1, broadcast::Sender::subscribe);
        let kept = last.map(|last| match recent.after(last.seq) {
            Some(missed) if last.run == self.run => missed.cloned().collect(),
            _ => vec![Stamped {
                seq: Some(recent.newest),
                ..Stamped::resync()
            }],
        });
        drop(recent);
        let next = BroadcastStream::new(receiver).map(|stamped| match stamped {
            Ok(stamped) => stamped,
            Err(BroadcastStreamRecvError::Lagged(_)) => Stamped::resync(),
        });
        tokio_stream::iter(kept.unwrap_or_default()).chain(next)
    }

    pub(crate) fn latest_id(&self) -> FeedEventId {
        self.id(self.lock().newest)
    }

    /// The id of this run's event `seq`.
    const fn id(&self, seq: u64) -> FeedEventId {
        FeedEventId { run: self.run, seq }
    }
}

/// One open live feed, counted until it is dropped.
struct OpenFeed(watch::Sender<usize>);

impl OpenFeed {
    fn count_in(open_feeds: &watch::Sender<usize>) -> Self {
        open_feeds.send_modify(|open| *open += 1);
        Self(open_feeds.clone())
    }
}

impl Drop for OpenFeed {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open -= 1);
    }
}

/// `GET /api/v0/live`'s query.
#[derive(Clone, Debug, Default, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct LiveQuery {
    /// Keeps only session changes: this session's.
    #[param(value_type = Option<String>)]
    session: Option<SessionId>,
    /// Keeps only session changes: those naming this tree, beside `session`'s.
    #[param(value_type = Option<String>)]
    tree: Option<SessionId>,
    /// The id of the last event a feed received, for a page that opens a new feed in its place;
    /// a reconnecting `EventSource` sends it as `Last-Event-ID`, which wins.
    #[param(value_type = Option<String>)]
    last_event_id: Option<FeedEventId>,
}

impl LiveQuery {
    /// Whether `tenant`'s feed under this query carries `event`.
    fn shows(&self, tenant: TenantId, event: &LiveEvent) -> bool {
        let is_filtered = self.session.is_some() || self.tree.is_some();
        match event {
            LiveEvent::SessionChanged(change) => {
                change.tenant_id == tenant
                    && (!is_filtered
                        || self.session == Some(change.session_id)
                        || matches!(change.part, SessionPart::Facts { tree_id: Some(tree_id) }
                            if self.tree == Some(tree_id)))
            }
            LiveEvent::Resync | LiveEvent::Tick => true,
            LiveEvent::StateChanged {
                tenant_id,
                session_id,
                root_id,
                ..
            } => {
                *tenant_id == tenant
                    && (!is_filtered
                        || self.session == Some(*session_id)
                        || self.tree == Some(*root_id))
            }
            LiveEvent::Alert { tenant_id, .. } => *tenant_id == tenant && !is_filtered,
            LiveEvent::NormalizerProgress(_) => !is_filtered,
        }
    }
}

/// The id of the last event a feed received: the `Last-Event-ID` header's, which a reconnecting
/// `EventSource` sends, else `query_id`; refused when the header isn't an id.
fn last_event_id(
    headers: &HeaderMap,
    query_id: Option<FeedEventId>,
) -> Result<Option<FeedEventId>, Problem> {
    let Some(header) = headers.get("last-event-id") else {
        return Ok(query_id);
    };
    let id = header.to_str().ok().and_then(|id| id.parse().ok());
    id.map(Some).ok_or_else(|| {
        Problem::detailed(
            ProblemKind::InvalidRequest,
            "the Last-Event-ID header isn't a live event id".to_owned(),
        )
    })
}

/// Streams live events. Each event's id lets a feed that reconnects with it as `Last-Event-ID`,
/// or a new one with it as `last_event_id`, get the events it missed, or a `resync` when the
/// server no longer keeps them.
#[utoipa::path(
    get,
    path = "/api/v0/live",
    params(LiveQuery),
    responses(
        (status = 200, description = "A stream of live events", body = LiveEvent, content_type = "text/event-stream"),
        (status = 400, description = "A parameter or the Last-Event-ID header doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The caller's tenant wasn't resolved", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn live(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(query): Params<LiveQuery>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, Problem> {
    let tenant = app.tenant(caller).await?;
    let last = last_event_id(&headers, query.last_event_id)?;
    let feed = Arc::clone(&app.live);
    let open = OpenFeed::count_in(&app.open_feeds);
    let deletions = Arc::clone(&app.deletions);
    let events = feed
        .subscribe(last)
        .filter(move |stamped| query.shows(tenant, &stamped.event))
        .filter(move |stamped| {
            let listed = deletions.listed();
            match &*stamped.event {
                LiveEvent::StateChanged { session_id, root_id, state, .. } =>
                    crate::states::visible(&listed, *session_id, *root_id, &state.state),
                LiveEvent::SessionChanged(change) => listed.get(change.session_id).is_none()
                    && !matches!(change.part, SessionPart::Facts { tree_id: Some(root) } if listed.get(root).is_some()),
                LiveEvent::Alert { .. } | LiveEvent::Resync | LiveEvent::Tick | LiveEvent::NormalizerProgress(_) => true,
            }
        })
        .map(move |Stamped { seq, mut event }| {
            // The feed is open for as long as its client reads this stream.
            let _open = &open;
            let sse = Event::default();
            let sse = match seq {
                Some(seq) => sse.id(feed.id(seq).to_string()),
                None => sse,
            };
            if caller.require_content_permission().is_err()
                && matches!(*event, LiveEvent::StateChanged { .. })
                && let LiveEvent::StateChanged { state, .. } = Arc::make_mut(&mut event)
            {
                state.hide_content();
            }
            sse.json_data(&*event)
        });
    // nginx collects a response before it passes it on unless this header says not to, which
    // would hold the ticks back and make every page report an outage.
    Ok(([("x-accel-buffering", "no")], Sse::new(with_ticks(events))))
}

fn with_ticks(
    events: impl Stream<Item = Result<Event, axum::Error>>,
) -> impl Stream<Item = Result<Event, axum::Error>> {
    let period = std::time::Duration::from_secs(2);
    let mut timer = tokio::time::interval(period);
    timer.reset();
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let ticks = tokio_stream::wrappers::IntervalStream::new(timer)
        .map(|_| Some(Event::default().json_data(LiveEvent::Tick)));
    // End the heartbeat with the feed so graceful shutdown can drain the connection.
    events
        .map(Some)
        .chain(tokio_stream::once(None))
        .merge(ticks)
        .map_while(std::convert::identity)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use chrono::{DateTime, Utc};
    use proptest::prelude::*;
    use scry_schema::SubjectRef;
    use uuid::Uuid;

    use super::*;
    use crate::metrics::MetricUnit;
    use crate::monitors::{
        AlertState, AlertTarget, DimensionValue, MonitorCategory, OpenedAlert, Severity,
    };

    fn now() -> DateTime<Utc> {
        "2026-11-02T00:00:00Z".parse().expect("a valid instant")
    }

    fn session(n: u8) -> SessionId {
        SessionId::from_bytes([n; 16])
    }

    fn tenant(n: u128) -> TenantId {
        TenantId::from_uuid(Uuid::from_u128(n))
    }

    #[tokio::test(start_paused = true)]
    async fn ticks_have_no_id_and_end_with_the_feed() {
        let (sender, receiver) = tokio::sync::mpsc::channel(1);
        let stream = tokio_stream::wrappers::ReceiverStream::new(receiver);
        let mut body = Sse::new(with_ticks(stream))
            .into_response()
            .into_body()
            .into_data_stream();
        assert!(
            tokio::time::timeout(Duration::from_millis(1999), body.next())
                .await
                .is_err()
        );
        let tick = tokio::time::timeout(Duration::from_millis(2), body.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(tick.as_ref(), b"data: {\"kind\":\"tick\"}\n\n");
        drop(sender);
        assert!(body.next().await.is_none());
    }

    #[test]
    fn a_state_change_reaches_the_session_and_tree_only_in_their_tenant() {
        let event = LiveEvent::StateChanged {
            number: 1,
            tenant_id: tenant(1),
            session_id: session(2),
            root_id: session(3),
            state: (&scry_schema::SessionState::Unknown).into(),
        };
        let mut query = LiveQuery::default();
        assert!(query.shows(tenant(1), &event));
        assert!(!query.shows(tenant(2), &event));
        query.session = Some(session(1));
        assert!(!query.shows(tenant(1), &event));
        query.tree = Some(session(3));
        assert!(query.shows(tenant(1), &event));
        assert!(query.shows(tenant(1), &LiveEvent::Tick));
    }

    fn change(tenant_id: TenantId, session_id: SessionId, tree_id: Option<SessionId>) -> LiveEvent {
        LiveEvent::SessionChanged(SessionChange {
            tenant_id,
            session_id,
            part: SessionPart::Facts { tree_id },
        })
    }

    fn progress(done_hi: u64) -> LiveEvent {
        LiveEvent::NormalizerProgress(NormalizerProgress {
            normalizer: "test.n".to_owned(),
            raw_table: "raw_otel_logs".to_owned(),
            done_hi,
        })
    }

    /// A firing alert of a monitor `tenant_id` holds.
    fn alert(tenant_id: TenantId) -> LiveEvent {
        LiveEvent::Alert {
            tenant_id,
            alert: Alert {
                monitor_id: Uuid::nil(),
                name: "n".to_owned(),
                category: MonitorCategory::Behaviour,
                subject: SubjectRef::monitor(Uuid::nil()),
                fingerprint: Some("monitors:m:[]".parse().expect("a fingerprint")),
                state: AlertState::Firing {
                    alert: OpenedAlert {
                        alert_id: Uuid::nil(),
                        target: AlertTarget::Group {
                            group: vec![DimensionValue {
                                dimension: "harness".to_owned(),
                                value: "codex".to_owned(),
                            }],
                        },
                        severity: Severity::Critical,
                        unit: Some(MetricUnit::Count),
                    },
                    fired_at: now(),
                    value: Some(1.0),
                },
            },
        }
    }

    #[test]
    fn each_event_has_one_kind_key_naming_its_variant() {
        let alert = alert(tenant(1));
        let transcript = LiveEvent::SessionChanged(SessionChange {
            tenant_id: tenant(1),
            session_id: session(0xab),
            part: SessionPart::Transcript {
                from: "f".to_owned(),
            },
        });
        let facts = change(tenant(1), session(0xab), None);
        // As text, since parsing JSON keeps only the last of two equal keys.
        let json = |event: &LiveEvent| serde_json::to_string(event).expect("serializes");
        assert_eq!(
            json(&alert),
            r#"{"kind":"alert","alert":{"monitor_id":"00000000-0000-0000-0000-000000000000","name":"n","category":"behaviour","subject":"monitor:00000000-0000-0000-0000-000000000000","fingerprint":"monitors:m:[]","state":{"kind":"firing","alert_id":"00000000-0000-0000-0000-000000000000","target":{"kind":"group","group":[{"dimension":"harness","value":"codex"}]},"severity":"critical","unit":"count","fired_at":"2026-11-02T00:00:00Z","value":1.0}}}"#
        );
        assert_eq!(
            json(&progress(1)),
            r#"{"kind":"normalizer_progress","normalizer":"test.n","raw_table":"raw_otel_logs","done_hi":1}"#
        );
        // The tenant stays on the server.
        assert_eq!(
            json(&transcript),
            r#"{"kind":"session_changed","session_id":"abababababababababababababababab","part":"transcript","from":"f"}"#
        );
        // Each part carries only its own data.
        assert_eq!(
            json(&facts),
            r#"{"kind":"session_changed","session_id":"abababababababababababababababab","part":"facts","tree_id":null}"#
        );
        assert_eq!(json(&LiveEvent::Resync), r#"{"kind":"resync"}"#);
    }

    #[test]
    fn no_tenants_event_reaches_another_tenants_feed_and_a_filtered_one_carries_only_its_sessions()
    {
        let (a, b) = (tenant(1), tenant(2));
        let all = LiveQuery::default();
        let one = LiveQuery {
            session: Some(session(1)),
            tree: Some(session(9)),
            ..LiveQuery::default()
        };
        assert!(all.shows(a, &change(a, session(1), None)));
        assert!(!all.shows(b, &change(a, session(1), None)));
        // A monitor's alert goes to its tenant's unfiltered feeds alone; the install's progress
        // goes to every unfiltered feed, as its REST reads do.
        assert!(all.shows(a, &alert(a)));
        assert!(!all.shows(b, &alert(a)));
        assert!(!one.shows(a, &alert(a)));
        assert!(all.shows(a, &progress(1)));
        assert!(all.shows(b, &progress(1)));
        assert!(one.shows(a, &change(a, session(1), None)));
        assert!(one.shows(a, &change(a, session(2), Some(session(9)))));
        assert!(!one.shows(a, &change(a, session(2), Some(session(8)))));
        assert!(!one.shows(a, &change(a, session(2), None)));
        assert!(!one.shows(b, &change(a, session(1), Some(session(9)))));
        assert!(!one.shows(a, &progress(1)));
        assert!(one.shows(b, &LiveEvent::Resync));
        // A tree filter alone keeps no change that names no tree.
        let tree_only = LiveQuery {
            tree: Some(session(9)),
            ..LiveQuery::default()
        };
        assert!(!tree_only.shows(a, &change(a, session(9), None)));
    }

    /// The events of `stream`, which must end, as JSON, with their seqs.
    async fn seen(stream: impl Stream<Item = Stamped>) -> Vec<(Option<u64>, String)> {
        let events: Vec<Stamped> = tokio::time::timeout(Duration::from_secs(5), stream.collect())
            .await
            .expect("the events end with the recorder");
        events
            .iter()
            .map(|stamped| {
                let json = serde_json::to_string(&*stamped.event).expect("serializes");
                (stamped.seq, json)
            })
            .collect()
    }

    /// The seqs of `stream`'s events, which must end.
    async fn seqs(stream: impl Stream<Item = Stamped>) -> Vec<Option<u64>> {
        seen(stream).await.into_iter().map(|(seq, _)| seq).collect()
    }

    /// A resync carrying the id of event `seq`.
    fn resync(seq: Option<u64>) -> (Option<u64>, String) {
        (seq, r#"{"kind":"resync"}"#.to_owned())
    }

    /// A feed whose recorder kept `count` events and ended.
    async fn ended_feed(count: u64) -> Arc<LiveFeed> {
        let (sender, events) = broadcast::channel(16);
        let (feed, recorder) = record(events, 16);
        let recorder = tokio::spawn(recorder);
        for done_hi in 1..=count {
            sender
                .send(progress(done_hi))
                .expect("the recorder receives");
        }
        drop(sender);
        recorder.await.expect("the recorder ends with its senders");
        feed
    }

    #[tokio::test]
    async fn every_snapshot_reader_can_resume_across_a_change_before_connecting() {
        let (sender, events) = broadcast::channel(4);
        let (feed, recorder) = record(events, 4);
        let last = feed.latest_id();
        let subscribers: Vec<_> = (0..64).map(|_| feed.subscribe(Some(last))).collect();
        sender
            .send(LiveEvent::StateChanged {
                tenant_id: tenant(1),
                number: 7,
                session_id: session(1),
                root_id: session(1),
                state: (&scry_schema::SessionState::Unknown).into(),
            })
            .unwrap();
        drop(sender);
        recorder.await;
        for mut replay in subscribers.into_iter().chain([feed.subscribe(Some(last))]) {
            let stamped = replay.next().await.unwrap();
            assert_eq!(stamped.seq, Some(1));
            assert!(matches!(
                *stamped.event,
                LiveEvent::StateChanged { number: 7, .. }
            ));
            assert!(replay.next().await.is_none());
        }
        assert!(
            feed.subscribe(Some(feed.latest_id()))
                .next()
                .await
                .is_none()
        );
    }

    #[tokio::test]
    async fn reconnecting_after_a_restart_resyncs_even_when_the_sequence_exists() {
        let previous = ended_feed(1).await;
        let restarted = ended_feed(2).await;
        assert_eq!(
            seen(restarted.subscribe(Some(previous.id(1)))).await,
            [resync(Some(2))]
        );
    }

    #[tokio::test]
    async fn a_reconnect_gets_the_kept_events_it_missed_and_a_stale_or_foreign_id_a_resync() {
        let feed = ended_feed(3).await;
        assert_eq!(
            seqs(feed.subscribe(Some(feed.id(1)))).await,
            [Some(2), Some(3)]
        );
        assert_eq!(seqs(feed.subscribe(Some(feed.id(3)))).await, []);
        assert_eq!(seqs(feed.subscribe(None)).await, []);
        // An id the feed hasn't sent yet, one from another run, and one past every number: the
        // resync carries the newest event's id, so the next reconnect resumes after it.
        let foreign = FeedEventId {
            run: feed.run.wrapping_add(1),
            seq: 1,
        };
        for last in [feed.id(4), foreign, feed.id(u64::MAX)] {
            assert_eq!(
                seen(feed.subscribe(Some(last))).await,
                [resync(Some(3))],
                "{last}"
            );
        }
        assert_eq!(seqs(feed.subscribe(Some(feed.id(3)))).await, []);
        // Before the first event, the resync's id resumes at the first.
        let empty = ended_feed(0).await;
        assert_eq!(
            seen(empty.subscribe(Some(foreign))).await,
            [resync(Some(0))]
        );
    }

    #[tokio::test]
    async fn an_id_older_than_every_kept_event_gets_a_resync_with_the_newest_events_id() {
        let (sender, events) = broadcast::channel(RECENT_EVENTS + 8);
        let (feed, recorder) = record(events, 16);
        let recorder = tokio::spawn(recorder);
        for _ in 0..RECENT_EVENTS + 2 {
            sender
                .send(LiveEvent::Resync)
                .expect("the recorder receives");
        }
        drop(sender);
        recorder.await.expect("the recorder ends with its senders");

        // Events 1 and 2 are gone, so an id of 2 missed nothing kept and an id of 1 missed 2.
        let kept = seqs(feed.subscribe(Some(feed.id(2)))).await;
        assert_eq!(kept.len(), RECENT_EVENTS);
        assert_eq!(kept.first(), Some(&Some(3)));
        let newest = (RECENT_EVENTS + 2) as u64;
        assert_eq!(
            seen(feed.subscribe(Some(feed.id(1)))).await,
            [resync(Some(newest))]
        );
    }

    #[tokio::test]
    async fn a_subscription_gets_the_kept_events_then_each_new_one_and_ends_with_the_recorder() {
        let (sender, events) = broadcast::channel(16);
        let (feed, recorder) = record(events, 16);
        let recorder = tokio::spawn(recorder);
        for done_hi in 1..=3 {
            sender
                .send(progress(done_hi))
                .expect("the recorder receives");
        }
        while feed.lock().newest < 3 {
            tokio::task::yield_now().await;
        }

        // Taken while the recorder runs, so it ends only once the loops' senders are gone.
        let resumed = feed.subscribe(Some(feed.id(1)));
        let from_now = feed.subscribe(None);
        for done_hi in 4..=5 {
            sender
                .send(progress(done_hi))
                .expect("the recorder receives");
        }
        drop(sender);
        recorder.await.expect("the recorder ends with its senders");
        assert_eq!(
            seqs(resumed).await,
            [Some(2), Some(3), Some(4), Some(5)],
            "no gap or repeat between the kept events and the new ones"
        );
        assert_eq!(seqs(from_now).await, [Some(4), Some(5)]);
    }

    #[tokio::test]
    async fn a_subscriber_that_falls_behind_gets_one_resync_then_the_newest_events() {
        let (sender, events) = broadcast::channel(16);
        let (feed, recorder) = record(events, 2);
        let recorder = tokio::spawn(recorder);
        let behind = feed.subscribe(None);
        for done_hi in 1..=5 {
            sender
                .send(progress(done_hi))
                .expect("the recorder receives");
        }
        drop(sender);
        recorder.await.expect("the recorder ends with its senders");
        assert_eq!(seqs(behind).await, [None, Some(4), Some(5)]);
    }

    #[test]
    fn the_last_event_id_header_wins_over_the_query_and_one_that_isnt_an_id_is_refused() {
        let id = |seq| FeedEventId { run: 0xab, seq };
        let header = |value: &str| {
            let mut headers = HeaderMap::new();
            headers.insert(
                "last-event-id",
                value.parse().expect("a valid header value"),
            );
            headers
        };
        assert_eq!(
            last_event_id(&header(&id(2).to_string()), Some(id(1))).ok(),
            Some(Some(id(2)))
        );
        assert_eq!(
            last_event_id(&HeaderMap::new(), Some(id(1))).ok(),
            Some(Some(id(1)))
        );
        assert_eq!(last_event_id(&HeaderMap::new(), None).ok(), Some(None));
        assert!(last_event_id(&header("1"), Some(id(1))).is_err());
    }

    #[test]
    fn an_event_id_round_trips_and_only_run_dot_seq_parses() {
        let id = FeedEventId {
            run: 0xab,
            seq: u64::MAX,
        };
        assert_eq!(id.to_string(), "00000000000000ab.18446744073709551615");
        assert_eq!(id.to_string().parse(), Ok(id));
        for malformed in ["", "1", "ab", "ab.", ".1", "zz.1", "ab.-1", "ab.1.2"] {
            assert_eq!(
                malformed.parse::<FeedEventId>(),
                Err(ParseFeedEventIdError),
                "{malformed}"
            );
        }
    }

    proptest! {
        #[test]
        fn parsing_any_event_id_never_panics(id in ".*") {
            let _ = id.parse::<FeedEventId>();
        }
    }
}
