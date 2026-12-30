//! `core_scry_metric`: one point of a metric scry's own agent or collector reports about itself.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::RowHeader;
use super::metric_point::{MetricPoint, OtelMetricName, PointValue};
use crate::SessionId;
use crate::class::Column;

/// A `core_scry_metric` row: one point of one series.
///
/// Its event id derives from the metric, the emitter's host, the point's attributes, a sum's
/// series start and the time, so a point stored twice writes one row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScryMetricRow {
    /// The row header; `ts` is the point's time and `stream` its emitter's (`scry.agent`).
    #[serde(flatten)]
    pub header: RowHeader,
    /// The point's session, in the nullable session column core tables share
    /// ([`CoreTable::session_column`](crate::CoreTable::session_column)). scry's connector writes
    /// `None`, since a point belongs to no session, so a replay reads a point by its raw block.
    pub session_id: Option<SessionId>,
    /// The metric's name as its emitter writes it.
    pub metric: OtelMetricName,
    /// The metric's unit as its emitter writes it (`By`, `{record}`); empty when it names none.
    pub unit: Box<str>,
    /// Whether the value is a gauge's reading, a sum's total or a histogram's samples, stored as
    /// its [`MetricPointColumns`](super::MetricPointColumns).
    #[serde(flatten)]
    pub point: MetricPoint,
    /// The point's value: a gauge's reading, a sum's total or a histogram's sum of its samples,
    /// since its series' start or its previous point.
    pub value: PointValue,
    /// The point's attributes, which tell its series apart (`reason`, `data_type`).
    pub metric_attributes: BTreeMap<String, String>,
}

pub(super) const COLUMNS: &[Column] = &[
    Column::meta("session_id"),
    Column::meta("metric"),
    Column::meta("unit"),
    Column::meta("temporality"),
    Column::meta("is_monotonic"),
    Column::meta("series_start"),
    Column::meta("count"),
    Column::meta("value"),
    Column::meta("metric_attributes"),
];

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::CoreTable;
    use crate::entity::Temporality;
    use crate::entity::fixtures::{assert_round_trip, header, time};

    /// A sum point of a drop count, with every time set.
    pub(crate) fn scry_metric_row() -> ScryMetricRow {
        ScryMetricRow {
            header: header(CoreTable::ScryMetric, "m-1"),
            session_id: None,
            metric: "scry.agent.dropped_records".parse().expect("a valid name"),
            unit: "{record}".into(),
            point: MetricPoint::Sum {
                start: time(1),
                temporality: Temporality::Cumulative,
                is_monotonic: true,
            },
            value: PointValue(3.0),
            metric_attributes: BTreeMap::from([("reason".to_owned(), "too_large".to_owned())]),
        }
    }

    #[test]
    fn scry_metric_round_trip() {
        let sum = scry_metric_row();
        let gauge = ScryMetricRow {
            point: MetricPoint::Gauge,
            ..sum.clone()
        };
        let histogram = ScryMetricRow {
            point: MetricPoint::Histogram {
                start: time(1),
                temporality: Temporality::Delta,
                count: 4,
            },
            ..sum.clone()
        };
        for row in [gauge, sum, histogram] {
            assert_round_trip(CoreTable::ScryMetric, &row);
        }
    }
}
