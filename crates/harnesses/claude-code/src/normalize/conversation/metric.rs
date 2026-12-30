//! OTel metric points no other surface records, active time and lines of code, to
//! `core_session_metric` rows in the session each point names.

use std::collections::BTreeMap;
use std::sync::Arc;

use scry_pipeline::{
    MapOutcome, Normalizer, RawInput, RawMetric, RawSignal, RowContext, RuleName, SkipRule,
    SkippedRecord,
};
use scry_schema::{CoreRow, CoreTable, EventId, NativeId, NormalizerId, SessionMetricRow};

use super::{owner, session_id};
use crate::capture::ids;
use crate::normalize::Identity;
use crate::normalize::inventory::{CONVERSATION_METRIC, METRIC_KINDS};

scry_pipeline::read_kinds! {
    /// An OTel metric this normalizer reads, by name.
    pub(crate) enum ReadMetric {
        ActiveTime => "claude_code.active_time.total",
        LinesOfCode => "claude_code.lines_of_code.count",
    }
}

impl ReadMetric {
    /// The attributes that tell the metric's series apart within a session, each an enum or a model
    /// name (Claude Code 2.1.312 and 2.1.325).
    pub(crate) const fn series_attributes(self) -> &'static [&'static str] {
        match self {
            Self::ActiveTime => &["type"],
            Self::LinesOfCode => &["type", "model"],
        }
    }
}

/// A point that names no session, which Claude Code sends when
/// `OTEL_METRICS_INCLUDE_SESSION_ID=false`: no session row can hold it.
pub(crate) const NO_SESSION: SkipRule = SkipRule {
    name: RuleName::new("no_session"),
    source: "Claude Code 2.1.312 and 2.1.325 add `session.id` to a point's attributes only while \
             `OTEL_METRICS_INCLUDE_SESSION_ID` is on",
    record: SkippedRecord::NothingToWrite,
};

/// Maps each point of a metric it reads to one `core_session_metric` row.
pub(crate) struct MetricNormalizer(Identity);

impl MetricNormalizer {
    pub(crate) fn new() -> Self {
        Self(Identity::new(
            CONVERSATION_METRIC,
            [Arc::clone(&METRIC_KINDS)],
        ))
    }
}

impl Normalizer for MetricNormalizer {
    fn id(&self) -> &NormalizerId {
        &self.0.id
    }

    fn version(&self) -> u32 {
        2
    }

    fn inputs(&self) -> &[RawInput] {
        &self.0.inputs
    }

    fn map(&self, record: RowContext<'_>) -> MapOutcome {
        // Its input is the sum table, which holds only metric points.
        let RawSignal::Metric(metric) = &record.raw().signal else {
            return MapOutcome::Malformed;
        };
        let Some(read) = ReadMetric::parse(&metric.name) else {
            return MapOutcome::Unmapped;
        };
        let Some(session) = ids(record.raw()).session else {
            return MapOutcome::Skipped(NO_SESSION);
        };
        let metric_attributes = read
            .series_attributes()
            .iter()
            .filter_map(|&key| metric.attributes.get_key_value(key))
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        let row = SessionMetricRow {
            header: record.header(point_id(&session, metric), metric.time, BTreeMap::new()),
            session_id: session_id(&session),
            metric: read
                .as_str()
                .parse()
                .expect("a read metric's name is valid"),
            point: metric.point,
            value: metric.value,
            metric_attributes,
        };
        MapOutcome::Mapped(CoreRow::SessionMetric(Box::new(row)).into())
    }
}

/// A point's id. A point has no native id: its metric, session, attributes, series start and
/// time tell it apart, so a point sent twice keeps one id.
fn point_id(session: &NativeId, metric: &RawMetric) -> EventId {
    let key = serde_json::json!({
        "metric": metric.name,
        "session": session,
        "attributes": metric.attributes,
        "start": metric.point.series_start(),
        "time": metric.time,
    });
    // JSON escapes every control character, so the key never holds the parts' separator.
    let key: NativeId = key
        .to_string()
        .parse()
        .expect("a JSON object is a non-empty key part");
    EventId::derive_in(CoreTable::SessionMetric, owner(), &[&key])
}

#[cfg(test)]
mod tests {
    use chrono::TimeDelta;
    use proptest::prelude::*;
    use scry_pipeline::{RecordOutcome, test_util};
    use scry_schema::{MetricPoint, PointValue, Temporality};

    use super::super::records::{harness_normalizers, metric, native, outcome, point, received};
    use super::*;

    /// The one row `record` maps to.
    fn row(record: &scry_pipeline::RawRecord) -> SessionMetricRow {
        let rows = test_util::rows(&harness_normalizers(), record);
        let [CoreRow::SessionMetric(row)] = rows.as_slice() else {
            panic!("one session metric row, got {rows:?}");
        };
        (**row).clone()
    }

    #[test]
    fn active_time_and_lines_of_code_map_to_their_sessions_points() {
        let cases = [
            ("claude_code.active_time.total", 4.5, vec![("type", "cli")]),
            (
                "claude_code.lines_of_code.count",
                12.0,
                vec![("type", "added"), ("model", "claude-opus-5-5")],
            ),
        ];
        for (name, value, own) in cases {
            let record = point(name, value, &own);
            assert_eq!(outcome(&record), RecordOutcome::Mapped, "{name}");
            let row = row(&record);
            let expected: BTreeMap<String, String> = own
                .iter()
                .map(|&(key, value)| (key.to_owned(), value.to_owned()))
                .collect();
            assert_eq!(
                (
                    row.session_id,
                    row.metric.as_str(),
                    row.value,
                    row.header.ts,
                    row.metric_attributes,
                ),
                (
                    session_id(&native("s-1")),
                    name,
                    PointValue(value),
                    received(),
                    expected,
                ),
            );
            assert_eq!(
                row.point,
                MetricPoint::Sum {
                    start: received() - TimeDelta::minutes(1),
                    temporality: Temporality::Delta,
                    is_monotonic: true,
                }
            );
        }
    }

    #[test]
    fn a_point_keeps_its_id_when_sent_again_and_differs_by_session_series_and_time() {
        let id = |record: &scry_pipeline::RawRecord| row(record).header.event_id;
        let first = point("claude_code.active_time.total", 4.5, &[("type", "cli")]);
        let mut resent = first.clone();
        resent.block = 2;
        assert_eq!(id(&first), id(&resent));

        let other_session = point(
            "claude_code.active_time.total",
            4.5,
            &[("session.id", "s-2"), ("type", "cli")],
        );
        let user = point("claude_code.active_time.total", 4.5, &[("type", "user")]);
        let mut later = first.clone();
        if let RawSignal::Metric(metric) = &mut later.signal {
            metric.time += TimeDelta::minutes(1);
        }
        for other in [other_session, user, later] {
            assert_ne!(id(&first), id(&other));
        }
    }

    #[test]
    fn every_other_metric_is_skipped_as_a_copy_of_its_owners_fact() {
        for (name, rule) in [
            ("claude_code.session.count", "session_count_copy"),
            ("claude_code.token.usage", "token_usage_copy"),
            ("claude_code.cost.usage", "cost_usage_copy"),
            ("claude_code.commit.count", "commit_count_copy"),
            ("claude_code.pull_request.count", "pull_request_count_copy"),
            ("claude_code.code_edit_tool.decision", "edit_decision_copy"),
        ] {
            let counted = outcome(&point(name, 1.0, &[]));
            let RecordOutcome::Skipped(skipped) = counted else {
                panic!("{name}: {counted:?}");
            };
            assert_eq!(skipped.name.as_str(), rule, "{name}");
        }
    }

    #[test]
    fn a_point_that_names_no_session_is_skipped() {
        let sessionless = metric("claude_code.active_time.total", 4.5, &[("type", "cli")]);
        assert_eq!(outcome(&sessionless), RecordOutcome::Skipped(NO_SESSION));
    }

    #[test]
    fn a_point_of_an_undeclared_metric_is_unmapped() {
        let undeclared = point("claude_code.brand_new.count", 1.0, &[]);
        assert_eq!(outcome(&undeclared), RecordOutcome::Unmapped);
    }

    proptest! {
        #[test]
        fn mapping_any_point_never_panics(
            name in prop_oneof![
                Just(ReadMetric::ActiveTime.as_str().to_owned()),
                Just(ReadMetric::LinesOfCode.as_str().to_owned()),
                ".*",
            ],
            key in ".*",
            value in ".*",
            number in proptest::num::f64::ANY,
        ) {
            let record = metric(&name, number, &[("session.id", value.as_str()), (&key, &value)]);
            let _ = MetricNormalizer::new().map(RowContext::new(&record, 1));
        }
    }
}
