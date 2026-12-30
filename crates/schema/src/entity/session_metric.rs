//! `core_session_metric`: one point of a harness's own OTel metric that names its session.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::RowHeader;
use super::metric_point::{MetricPoint, OtelMetricName, PointValue};
use crate::SessionId;
use crate::class::Column;

/// A `core_session_metric` row: one point of one series, placed in the session the point names.
///
/// Its event id derives from the metric, the point's attributes and session, its series start
/// and its time, so a point sent twice writes one row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMetricRow {
    /// The row header; `ts` is the point's time, the end of the window a delta point counts.
    #[serde(flatten)]
    pub header: RowHeader,
    /// The session the point names; Claude Code names the root session on a subagent's points.
    pub session_id: SessionId,
    /// The metric's name as the harness writes it (`claude_code.active_time.total`).
    pub metric: OtelMetricName,
    /// Whether the value is a gauge's reading, a sum's total or a histogram's samples, stored as
    /// its [`MetricPointColumns`](super::MetricPointColumns).
    #[serde(flatten)]
    pub point: MetricPoint,
    /// The point's value: a gauge's reading, a sum's total or a histogram's sum of its samples,
    /// since its series' start or its previous point.
    pub value: PointValue,
    /// The point's attributes that tell its series apart within the session (`type`, `model`),
    /// without its session and the identity attributes the session's other rows hold.
    pub metric_attributes: BTreeMap<String, String>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("metric"),
    Column::meta("temporality"),
    Column::meta("is_monotonic"),
    Column::meta("series_start"),
    Column::meta("count"),
    Column::meta("value"),
    // A harness keeps only attributes that hold an enum or a model name here, never free text.
    Column::meta("metric_attributes"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::Temporality;
    use crate::entity::fixtures::{assert_round_trip, header, id, time};

    /// A delta point of a session's lines added.
    pub(crate) fn session_metric_row() -> SessionMetricRow {
        SessionMetricRow {
            header: header(CoreTable::SessionMetric, "m-1"),
            session_id: id("s-1"),
            metric: "claude_code.lines_of_code.count"
                .parse()
                .expect("a valid name"),
            point: MetricPoint::Sum {
                start: time(1),
                temporality: Temporality::Delta,
                is_monotonic: true,
            },
            value: PointValue(12.0),
            metric_attributes: BTreeMap::from([("type".to_owned(), "added".to_owned())]),
        }
    }

    #[test]
    fn session_metric_round_trip() {
        assert_round_trip(CoreTable::SessionMetric, &session_metric_row());
    }
}
