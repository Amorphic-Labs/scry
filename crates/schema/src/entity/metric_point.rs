//! An OTel metric point's kind and columns, shared by `core_scry_metric` and
//! `core_session_metric`.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::name::check_non_empty;

string_newtype! {
    /// An OTel metric's name as its emitter writes it (`scry.agent.dropped_records`,
    /// `claude_code.active_time.total`).
    pub struct OtelMetricName, checked by check_non_empty;
}

string_enum! {
    /// What a sum's or histogram's value counts since (OTel's aggregation temporality).
    pub enum Temporality {
        /// The series' previous point.
        Delta => "delta",
        /// The series' start, so the value restarts at 0 with its emitter.
        Cumulative => "cumulative",
    }
}

/// A metric point's value: a gauge's or sum's number, which OTel sends as a double or an integer
/// and the raw table stores as a double, or a histogram's sum of its samples.
///
/// OTLP makes a histogram's sum optional, and the raw table stores an absent one as 0, so a
/// histogram sent without its sum reads as 0, like one whose samples sum to 0.
///
/// Two values are equal when their bits are, so a value is `Eq` and a `NaN` equals itself.
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PointValue(pub f64);

impl PartialEq for PointValue {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for PointValue {}

/// What a metric point's value is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "MetricPointColumns", into = "MetricPointColumns")]
pub enum MetricPoint {
    /// A reading at the point's time.
    Gauge,
    /// A running total, counted since `start` or since the series' previous point.
    Sum {
        /// `StartTimeUnix`: when the series started, which a cumulative sum counts from.
        start: DateTime<Utc>,
        /// `AggregationTemporality`: whether the value counts since `start` or since the
        /// series' previous point.
        temporality: Temporality,
        /// `IsMonotonic`: whether the sum only grows.
        is_monotonic: bool,
    },
    /// A distribution of samples, whose value is their sum (0 when the point sent none), counted
    /// since `start` or since the series' previous point.
    Histogram {
        /// `StartTimeUnix`: when the series started, which a cumulative histogram counts from.
        start: DateTime<Utc>,
        /// `AggregationTemporality`: whether the samples count since `start` or since the
        /// series' previous point.
        temporality: Temporality,
        /// `Count`: how many samples the point holds.
        count: u64,
    },
    /// A distribution whose buckets grow by a power of two, which a row stores as a
    /// [`Self::Histogram`]: both keep only their sum and count.
    ExponentialHistogram {
        /// `StartTimeUnix`: when the series started, which a cumulative histogram counts from.
        start: DateTime<Utc>,
        /// `AggregationTemporality`: whether the samples count since `start` or since the
        /// series' previous point.
        temporality: Temporality,
        /// `Count`: how many samples the point holds.
        count: u64,
    },
}

impl MetricPoint {
    /// When a sum's or histogram's series started; `None` for a gauge, whose value is a reading.
    pub const fn series_start(&self) -> Option<DateTime<Utc>> {
        match *self {
            Self::Gauge => None,
            Self::Sum { start, .. }
            | Self::Histogram { start, .. }
            | Self::ExponentialHistogram { start, .. } => Some(start),
        }
    }
}

/// A [`MetricPoint`] as its row's columns: a sum's temporality, monotonicity and series start, a
/// histogram's temporality, series start and count, and null and false for a gauge.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MetricPointColumns {
    /// What a sum's or histogram's value counts since; `None` for a gauge, whose value is a
    /// reading.
    pub temporality: Option<Temporality>,
    /// Whether a sum only grows; false for a gauge and a histogram.
    pub is_monotonic: bool,
    /// When a sum's or histogram's series started; `None` for a gauge.
    pub series_start: Option<DateTime<Utc>>,
    /// How many samples a histogram's point holds; `None` for a gauge and a sum.
    pub count: Option<u64>,
}

/// Stored point columns that no [`MetricPoint`] writes, such as a temporality without a series
/// start.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "a sum names its temporality and series start, a histogram those and its count and is not \
     monotonic, and a gauge none and is not monotonic"
)]
pub struct InvalidMetricPointError;

impl From<MetricPoint> for MetricPointColumns {
    fn from(point: MetricPoint) -> Self {
        let series_start = point.series_start();
        match point {
            MetricPoint::Gauge => Self {
                temporality: None,
                is_monotonic: false,
                series_start,
                count: None,
            },
            MetricPoint::Sum {
                temporality,
                is_monotonic,
                ..
            } => Self {
                temporality: Some(temporality),
                is_monotonic,
                series_start,
                count: None,
            },
            MetricPoint::Histogram {
                temporality, count, ..
            }
            | MetricPoint::ExponentialHistogram {
                temporality, count, ..
            } => Self {
                temporality: Some(temporality),
                is_monotonic: false,
                series_start,
                count: Some(count),
            },
        }
    }
}

impl TryFrom<MetricPointColumns> for MetricPoint {
    type Error = InvalidMetricPointError;

    fn try_from(columns: MetricPointColumns) -> Result<Self, Self::Error> {
        let MetricPointColumns {
            temporality,
            is_monotonic,
            series_start,
            count,
        } = columns;
        match (temporality, series_start, count) {
            (None, None, None) if !is_monotonic => Ok(Self::Gauge),
            (Some(temporality), Some(start), None) => Ok(Self::Sum {
                start,
                temporality,
                is_monotonic,
            }),
            (Some(temporality), Some(start), Some(count)) if !is_monotonic => Ok(Self::Histogram {
                start,
                temporality,
                count,
            }),
            _ => Err(InvalidMetricPointError),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entity::fixtures::time;

    #[test]
    fn point_columns_no_point_writes_are_invalid() {
        let columns = |temporality, is_monotonic, series_start, count| MetricPointColumns {
            temporality,
            is_monotonic,
            series_start,
            count,
        };
        let cumulative = Some(Temporality::Cumulative);
        for invalid in [
            columns(cumulative, true, None, None),
            columns(None, false, Some(time(1)), None),
            columns(None, true, None, None),
            columns(None, false, None, Some(4)),
            columns(cumulative, true, Some(time(1)), Some(4)),
        ] {
            assert_eq!(MetricPoint::try_from(invalid), Err(InvalidMetricPointError));
        }
        assert_eq!(
            MetricPoint::try_from(columns(None, false, None, None)),
            Ok(MetricPoint::Gauge)
        );
        assert_eq!(
            MetricPoint::try_from(columns(cumulative, false, Some(time(1)), None)),
            Ok(MetricPoint::Sum {
                start: time(1),
                temporality: Temporality::Cumulative,
                is_monotonic: false,
            })
        );
        assert_eq!(
            MetricPoint::try_from(columns(cumulative, false, Some(time(1)), Some(4))),
            Ok(MetricPoint::Histogram {
                start: time(1),
                temporality: Temporality::Cumulative,
                count: 4,
            })
        );
    }

    #[test]
    fn a_value_equals_one_of_the_same_bits() {
        assert_eq!(PointValue(f64::NAN), PointValue(f64::NAN));
        assert_ne!(PointValue(0.0), PointValue(-0.0));
    }
}
