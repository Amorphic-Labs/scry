//! The agent's own metrics: every 30 s it sends the free space on its state disk and the
//! collector's disk, the records it dropped, refused or held, the cursor saves that failed, and
//! each rule's values tagged, distinct and suppressed since it started, to the collector on
//! stream `scry.agent`, where the `scry` connector maps them into `core_scry_metric` for pipeline
//! health. The report goes even while the collector's disk is low, when the rest of the agent's
//! forwarding pauses.
//!
//! The counts are cumulative totals whose start time is the agent's start, so a report the
//! collector stored twice, or one it never took, changes no total: a reader takes the latest
//! point of each series and start time and sums across start times. Counts not yet reported when
//! the agent stops are lost, except the drops `scry hook` left files for: each file stays until the
//! collector took a report that counts it. An agent killed right after that counts it twice.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use opentelemetry_proto::tonic::metrics::v1::{
    AggregationTemporality, Gauge, Metric, NumberDataPoint, Sum, metric, number_data_point,
};
use scry_pipeline::envelope::{
    AGENT_CURSOR_SAVE_FAILURES, AGENT_DATA_DISK_FREE_BYTES, AGENT_DISTINCT_TAGGED_VALUES,
    AGENT_DROP_REASON, AGENT_DROPPED_RECORDS, AGENT_HELD_RECORDS, AGENT_REFUSED_RECORDS,
    AGENT_RULE, AGENT_SIGNAL, AGENT_STATE_DISK_FREE_BYTES, AGENT_SUPPRESSED_VALUES,
    AGENT_TAGGED_VALUES,
};
use scry_sanitizer::SecretFingerprint;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::watch;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;
use tracing::debug;

use crate::AgentError;
use crate::envelope::{Envelope, string_attribute};
use crate::forward::Forwarder;
use crate::spool;
use crate::tail::unix_nanos_now;

/// How often the agent reports.
pub(crate) const REPORT_INTERVAL: Duration = Duration::from_secs(30);

/// Declares [`DropReason`] from each variant's doc and spelling, so no variant lacks its spelling
/// or its place in `DropReason::ALL`.
macro_rules! drop_reasons {
    ($($(#[doc = $doc:literal])+ $variant:ident => $spelling:literal,)+) => {
        /// Why a record was dropped before it reached the collector.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
        pub(crate) enum DropReason {
            $($(#[doc = $doc])+ $variant,)+
        }

        impl DropReason {
            /// Every reason.
            pub(crate) const ALL: &[Self] = &[$(Self::$variant,)+];

            /// The reason as the `reason` attribute and a `scry hook` marker file spell it.
            pub(crate) const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $spelling,)+
                }
            }
        }
    };
}

drop_reasons! {
    /// The state disk had less than 1 GiB free for an OTLP request or 64 MiB for a hook or live
    /// record, or a spool write found it full or over quota.
    StateDiskFull => "state_disk_full",
    /// A spool write failed for another reason.
    SpoolWriteFailed => "spool_write_failed",
    /// A spool file or marker didn't parse, or a writer died before renaming its temporary file.
    SpoolUnreadable => "spool_unreadable",
    /// A spooled hook payload names a harness kind no running harness declares a hook stream
    /// for.
    NoHookStream => "no_hook_stream",
    /// A hook payload was over [`crate::HOOK_PAYLOAD_LIMIT_BYTES`].
    TooLarge => "too_large",
    /// The waiting hook records took [`crate::spool::HOOK_SPOOL_BYTES_MAX`] bytes.
    HookSpoolFull => "hook_spool_full",
}

impl fmt::Display for DropReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A marker file named no drop reason the agent knows.
#[derive(Debug, Error)]
#[error("unknown drop reason {reason}")]
pub(crate) struct UnknownDropReasonError {
    reason: Box<str>,
}

impl FromStr for DropReason {
    type Err = UnknownDropReasonError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .iter()
            .copied()
            .find(|reason| reason.as_str() == text)
            .ok_or_else(|| UnknownDropReasonError {
                reason: text.into(),
            })
    }
}

/// The OTLP signal of a passthrough request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum OtlpSignal {
    Logs,
    Traces,
    Metrics,
}

impl OtlpSignal {
    /// The signal as the `signal` attribute spells it.
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Logs => "logs",
            Self::Traces => "traces",
            Self::Metrics => "metrics",
        }
    }
}

/// The totals since the agent started, shared by every part that drops, refuses or holds a record,
/// saves the cursors or forwards tagged records.
#[derive(Debug, Default)]
pub(crate) struct Counts {
    totals: Mutex<Totals>,
    /// The files of `scry hook` whose drops are in the totals, to delete once a report told of them.
    counted: Mutex<Vec<PathBuf>>,
}

/// The totals at one moment.
#[derive(Debug, Default, PartialEq, Eq)]
struct Totals {
    dropped: BTreeMap<DropReason, u64>,
    refused: BTreeMap<OtlpSignal, u64>,
    held: u64,
    cursor_save_failures: u64,
    /// Values tagged, by rule.
    tagged: BTreeMap<Box<str>, TaggedValues>,
    /// Values not tagged because config ignores them, by rule.
    suppressed: BTreeMap<Box<str>, u64>,
}

/// One rule's tagged values: how many, and their secret fingerprints, whose count is the
/// distinct values tagged.
#[derive(Debug, Default, PartialEq, Eq)]
struct TaggedValues {
    count: u64,
    // std's set, not FxHash's: transcript text chooses the keys, so they could flood its buckets.
    // shortcut: every distinct fingerprint stays in memory, 32 bytes each; bound it with a
    // sketch such as HyperLogLog if a host tags millions of distinct values.
    fingerprints: HashSet<SecretFingerprint>,
}

impl TaggedValues {
    /// The distinct values among them.
    fn distinct_count(&self) -> u64 {
        self.fingerprints.len().try_into().unwrap_or(u64::MAX)
    }
}

/// The values one request's scans tagged and suppressed, which [`Counts::count_values`] counts
/// once the collector takes the request, so a request sent again counts once.
#[derive(Debug, Default)]
pub(crate) struct UncountedValues {
    /// Each tagged value's rule and secret fingerprint.
    pub(crate) tagged: Vec<(Box<str>, SecretFingerprint)>,
    /// Each suppressed value's rule.
    pub(crate) suppressed: Vec<Box<str>>,
}

/// Each rule's values tagged, distinct values tagged and values suppressed.
#[cfg(test)]
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct ValuesByRule {
    pub(crate) tagged: BTreeMap<Box<str>, u64>,
    pub(crate) distinct_tagged: BTreeMap<Box<str>, u64>,
    pub(crate) suppressed: BTreeMap<Box<str>, u64>,
}

impl Counts {
    /// Counts one dropped record.
    pub(crate) fn count_drop(&self, reason: DropReason) {
        self.count_drops(reason, 1);
    }

    /// Counts `records` dropped together, as the records of one OTLP request.
    pub(crate) fn count_drops(&self, reason: DropReason, records: u64) {
        // A count of 0, as for a relayed report alone, would still open a total the report sends.
        if records > 0 {
            *self.lock().dropped.entry(reason).or_default() += records;
        }
    }

    /// Counts the `drops` that the file `marked`, which `scry hook` left, stands for.
    pub(crate) fn count_marked(&self, reason: DropReason, drops: u64, marked: PathBuf) {
        // First, so a report that takes the file has its drops.
        self.count_drops(reason, drops);
        self.lock_counted().push(marked);
    }

    /// The files whose drops the totals have gained since this was last asked.
    pub(crate) fn take_counted(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.lock_counted())
    }

    /// Counts `records` of `signal` refused while the collector's disk was low.
    pub(crate) fn count_refusals(&self, signal: OtlpSignal, records: u64) {
        // As for drops, a count of 0 would still open a total.
        if records > 0 {
            *self.lock().refused.entry(signal).or_default() += records;
        }
    }

    /// Counts `records` the collector refused for good, held until the next start: one captured
    /// record, or the records of one spooled OTLP request.
    pub(crate) fn count_held(&self, records: u64) {
        self.lock().held += records;
    }

    /// Counts one failed cursor save.
    pub(crate) fn count_cursor_save_failure(&self) {
        self.lock().cursor_save_failures += 1;
    }

    /// Counts the values of a request the collector took.
    pub(crate) fn count_values(&self, values: UncountedValues) {
        let UncountedValues { tagged, suppressed } = values;
        let mut totals = self.lock();
        for (rule, fingerprint) in tagged {
            let rule_values = totals.tagged.entry(rule).or_default();
            rule_values.count += 1;
            rule_values.fingerprints.insert(fingerprint);
        }
        for rule in suppressed {
            *totals.suppressed.entry(rule).or_default() += 1;
        }
    }

    /// The drops counted so far.
    #[cfg(test)]
    pub(crate) fn dropped(&self) -> BTreeMap<DropReason, u64> {
        self.lock().dropped.clone()
    }

    /// The refusals counted so far.
    #[cfg(test)]
    pub(crate) fn refused(&self) -> BTreeMap<OtlpSignal, u64> {
        self.lock().refused.clone()
    }

    /// Each rule's values tagged, distinct values tagged and values suppressed so far.
    #[cfg(test)]
    pub(crate) fn values_by_rule(&self) -> ValuesByRule {
        let totals = self.lock();
        let tagged = |count: fn(&TaggedValues) -> u64| {
            totals
                .tagged
                .iter()
                .map(|(rule, values)| (rule.clone(), count(values)))
                .collect()
        };
        ValuesByRule {
            tagged: tagged(|values| values.count),
            distinct_tagged: tagged(TaggedValues::distinct_count),
            suppressed: totals.suppressed.clone(),
        }
    }

    /// The held records counted so far.
    #[cfg(test)]
    pub(crate) fn held(&self) -> u64 {
        self.lock().held
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Totals> {
        self.totals
            .lock()
            .expect("no count update panics while holding the lock")
    }

    fn lock_counted(&self) -> std::sync::MutexGuard<'_, Vec<PathBuf>> {
        self.counted
            .lock()
            .expect("no list update panics while holding the lock")
    }
}

/// Sends the agent's own metrics every `interval`.
pub(crate) struct Reporter {
    pub(crate) envelope: Arc<Envelope>,
    pub(crate) forwarder: Forwarder,
    pub(crate) counts: Arc<Counts>,
    /// The state disk's guard's reading; `None` while that guard is off.
    pub(crate) state_disk_free_bytes: Option<watch::Receiver<u64>>,
    /// The collector's disk's guard's reading, reported as the data disk's, the disk that holds
    /// Docker's data; `None` while that guard is off.
    pub(crate) queue_disk_free_bytes: Option<watch::Receiver<u64>>,
    pub(crate) interval: Duration,
}

impl Reporter {
    /// Reports every `interval` until cancelled; never fails. A report the collector doesn't
    /// take needs nothing more: the next one carries the same totals. Once it took one, the files
    /// of the drops in it are deleted.
    pub(crate) async fn run(self, cancel: CancellationToken) -> Result<(), AgentError> {
        let start = unix_nanos_now();
        let mut reports = tokio::time::interval(self.interval);
        reports.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The first tick is immediate, and nothing has been counted yet.
        reports.tick().await;
        let mut counted = Vec::new();
        loop {
            tokio::select! {
                () = cancel.cancelled() => return Ok(()),
                _ = reports.tick() => {}
            }
            counted.append(&mut self.counts.take_counted());
            // The lock is held only while the report is built, which awaits nothing.
            let metrics = self.metrics(&self.counts.lock(), start, unix_nanos_now());
            if metrics.is_empty() {
                continue;
            }
            let report = self.envelope.agent_metrics(metrics);
            match self.forwarder.report(report).await {
                Ok(()) => {
                    for marked in std::mem::take(&mut counted) {
                        spool::remove(&marked).await;
                    }
                }
                Err(error) => {
                    debug!(code = ?error.code(), "the agent's metrics wait for the next report");
                }
            }
        }
    }

    /// The report of `totals`, counted since `start_unix_nanos`, at `now_unix_nanos`: each
    /// disk's last reading and each non-zero total.
    fn metrics(&self, totals: &Totals, start_unix_nanos: u64, now_unix_nanos: u64) -> Vec<Metric> {
        let point = |count: u64, attribute: Option<(&str, &str)>| NumberDataPoint {
            attributes: attribute
                .map(|(key, value)| string_attribute(key, value))
                .into_iter()
                .collect(),
            start_time_unix_nano: start_unix_nanos,
            time_unix_nano: now_unix_nanos,
            value: Some(number_data_point::Value::AsInt(
                i64::try_from(count).unwrap_or(i64::MAX),
            )),
            ..NumberDataPoint::default()
        };
        let cumulative = |name: &str, data_points: Vec<NumberDataPoint>| Metric {
            name: name.to_owned(),
            unit: "{record}".to_owned(),
            data: Some(metric::Data::Sum(Sum {
                data_points,
                aggregation_temporality: AggregationTemporality::Cumulative.into(),
                is_monotonic: true,
            })),
            ..Metric::default()
        };
        let gauge = |name: &str, unit: &str, data_points: Vec<NumberDataPoint>| Metric {
            name: name.to_owned(),
            unit: unit.to_owned(),
            data: Some(metric::Data::Gauge(Gauge { data_points })),
            ..Metric::default()
        };
        let free_bytes = |name: &str, reading: &watch::Receiver<u64>| {
            let reading = NumberDataPoint {
                start_time_unix_nano: 0,
                ..point(*reading.borrow(), None)
            };
            gauge(name, "By", vec![reading])
        };

        let disks = [
            (AGENT_STATE_DISK_FREE_BYTES, &self.state_disk_free_bytes),
            (AGENT_DATA_DISK_FREE_BYTES, &self.queue_disk_free_bytes),
        ];
        let mut metrics: Vec<Metric> = disks
            .into_iter()
            .filter_map(|(name, reading)| Some(free_bytes(name, reading.as_ref()?)))
            .collect();
        if !totals.dropped.is_empty() {
            let points = totals
                .dropped
                .iter()
                .map(|(reason, count)| point(*count, Some((AGENT_DROP_REASON, reason.as_str()))))
                .collect();
            metrics.push(cumulative(AGENT_DROPPED_RECORDS, points));
        }
        if !totals.refused.is_empty() {
            let points = totals
                .refused
                .iter()
                .map(|(signal, count)| point(*count, Some((AGENT_SIGNAL, signal.as_str()))))
                .collect();
            metrics.push(cumulative(AGENT_REFUSED_RECORDS, points));
        }
        if totals.held > 0 {
            metrics.push(cumulative(
                AGENT_HELD_RECORDS,
                vec![point(totals.held, None)],
            ));
        }
        if totals.cursor_save_failures > 0 {
            let points = vec![point(totals.cursor_save_failures, None)];
            metrics.push(Metric {
                unit: "{save}".to_owned(),
                ..cumulative(AGENT_CURSOR_SAVE_FAILURES, points)
            });
        }
        let by_rule = |rule: &str, count: u64| point(count, Some((AGENT_RULE, rule)));
        let (tagged, distinct): (Vec<_>, Vec<_>) = totals
            .tagged
            .iter()
            .map(|(rule, values)| {
                let distinct = by_rule(rule, values.distinct_count());
                (by_rule(rule, values.count), distinct)
            })
            .unzip();
        if !tagged.is_empty() {
            metrics.push(Metric {
                unit: "{value}".to_owned(),
                ..cumulative(AGENT_TAGGED_VALUES, tagged)
            });
            metrics.push(gauge(AGENT_DISTINCT_TAGGED_VALUES, "{value}", distinct));
        }
        if !totals.suppressed.is_empty() {
            let suppressed = totals
                .suppressed
                .iter()
                .map(|(rule, count)| by_rule(rule, *count))
                .collect();
            metrics.push(Metric {
                unit: "{value}".to_owned(),
                ..cumulative(AGENT_SUPPRESSED_VALUES, suppressed)
            });
        }
        metrics
    }
}

#[cfg(test)]
mod tests {
    use opentelemetry_proto::tonic::common::v1::any_value;
    use scry_schema::{HostId, TenantId};
    use uuid::Uuid;

    use super::*;
    use crate::envelope::AgentAttributes;

    #[tokio::test]
    #[expect(clippy::too_many_lines, reason = "one expected metric per total")]
    async fn a_report_states_each_total_since_the_start_and_the_reading_at_the_report_time() {
        let envelope = Envelope::new(
            TenantId::from_uuid(Uuid::from_u128(1)),
            HostId::from_uuid(Uuid::from_u128(2)),
            &[],
            AgentAttributes::default(),
        );
        let collector = "127.0.0.1:9".parse().expect("an address");
        let (_state_reading, state_disk_free_bytes) = watch::channel(5);
        let (_queue_reading, queue_disk_free_bytes) = watch::channel(6);
        let reporter = Reporter {
            envelope: Arc::new(envelope),
            forwarder: crate::tests::forwarder(collector),
            counts: Arc::default(),
            state_disk_free_bytes: Some(state_disk_free_bytes),
            queue_disk_free_bytes: Some(queue_disk_free_bytes),
            interval: REPORT_INTERVAL,
        };
        let totals = Totals {
            dropped: BTreeMap::from([(DropReason::TooLarge, 2)]),
            refused: BTreeMap::from([(OtlpSignal::Logs, 4)]),
            held: 1,
            cursor_save_failures: 3,
            tagged: BTreeMap::from([(
                "github-pat".into(),
                TaggedValues {
                    count: 7,
                    fingerprints: [SecretFingerprint::of(b"a"), SecretFingerprint::of(b"b")].into(),
                },
            )]),
            suppressed: BTreeMap::from([("generic-api-key".into(), 8)]),
        };

        let metrics: Vec<_> = reporter
            .metrics(&totals, 10, 20)
            .into_iter()
            .map(|metric| {
                let points = match metric.data {
                    Some(metric::Data::Gauge(gauge)) => gauge.data_points,
                    Some(metric::Data::Sum(sum)) => sum.data_points,
                    _ => Vec::new(),
                };
                // Each point as its attribute, its value and its start and end times.
                let points: Vec<_> = points
                    .iter()
                    .map(|point| {
                        let attribute = point.attributes.first().and_then(|attribute| {
                            match attribute.value.as_ref()?.value.as_ref()? {
                                any_value::Value::StringValue(text) => {
                                    Some((attribute.key.clone(), text.clone()))
                                }
                                _ => None,
                            }
                        });
                        let Some(number_data_point::Value::AsInt(value)) = point.value else {
                            panic!("an integer point");
                        };
                        let times = (point.start_time_unix_nano, point.time_unix_nano);
                        (attribute, value, times)
                    })
                    .collect();
                (metric.name, metric.unit, points)
            })
            .collect();

        let attribute = |key: &str, value: &str| Some((key.to_owned(), value.to_owned()));
        let expected = [
            (AGENT_STATE_DISK_FREE_BYTES, "By", vec![(None, 5, (0, 20))]),
            (AGENT_DATA_DISK_FREE_BYTES, "By", vec![(None, 6, (0, 20))]),
            (
                AGENT_DROPPED_RECORDS,
                "{record}",
                vec![(attribute("reason", "too_large"), 2, (10, 20))],
            ),
            (
                AGENT_REFUSED_RECORDS,
                "{record}",
                vec![(attribute("signal", "logs"), 4, (10, 20))],
            ),
            (AGENT_HELD_RECORDS, "{record}", vec![(None, 1, (10, 20))]),
            (
                AGENT_CURSOR_SAVE_FAILURES,
                "{save}",
                vec![(None, 3, (10, 20))],
            ),
            (
                AGENT_TAGGED_VALUES,
                "{value}",
                vec![(attribute("rule", "github-pat"), 7, (10, 20))],
            ),
            (
                AGENT_DISTINCT_TAGGED_VALUES,
                "{value}",
                vec![(attribute("rule", "github-pat"), 2, (10, 20))],
            ),
            (
                AGENT_SUPPRESSED_VALUES,
                "{value}",
                vec![(attribute("rule", "generic-api-key"), 8, (10, 20))],
            ),
        ]
        .map(|(name, unit, points)| (name.to_owned(), unit.to_owned(), points));
        assert_eq!(metrics, expected);

        // A total still at zero isn't reported; the readings always are.
        let names: Vec<String> = reporter
            .metrics(&Totals::default(), 10, 20)
            .into_iter()
            .map(|metric| metric.name)
            .collect();
        assert_eq!(
            names,
            [AGENT_STATE_DISK_FREE_BYTES, AGENT_DATA_DISK_FREE_BYTES]
        );
    }

    #[test]
    fn a_value_tagged_again_counts_as_tagged_but_not_as_distinct() {
        let counts = Counts::default();
        let (a, b) = (SecretFingerprint::of(b"a"), SecretFingerprint::of(b"b"));
        let pat = || Box::from("github-pat");
        counts.count_values(UncountedValues {
            tagged: vec![(pat(), a), (pat(), a)],
            suppressed: Vec::new(),
        });
        // Distinct per rule: the same value under another rule is new to it.
        counts.count_values(UncountedValues {
            tagged: vec![(pat(), b), ("generic-api-key".into(), a)],
            suppressed: vec!["generic-api-key".into()],
        });
        let by_rule = |pairs: &[(&str, u64)]| -> BTreeMap<Box<str>, u64> {
            pairs.iter().map(|&(rule, n)| (rule.into(), n)).collect()
        };
        assert_eq!(
            counts.values_by_rule(),
            ValuesByRule {
                tagged: by_rule(&[("generic-api-key", 1), ("github-pat", 3)]),
                distinct_tagged: by_rule(&[("generic-api-key", 1), ("github-pat", 2)]),
                suppressed: by_rule(&[("generic-api-key", 1)]),
            }
        );
    }

    #[test]
    fn a_reason_parses_from_its_own_spelling() {
        for &reason in DropReason::ALL {
            assert_eq!(reason.as_str().parse::<DropReason>().ok(), Some(reason));
        }
        assert!("disk_full".parse::<DropReason>().is_err());
    }
}
