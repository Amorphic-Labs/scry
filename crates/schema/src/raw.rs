//! The raw layer: the collector exporter's tables, and a pointer to one raw row.

use serde::{Deserialize, Serialize};

string_enum! {
    /// A raw table in database `scry`.
    pub enum RawTable {
        /// OTLP log records, including every wrapped transcript line and hook payload.
        Logs => "raw_otel_logs",
        /// OTLP spans.
        Traces => "raw_otel_traces",
        /// OTLP sum metric points.
        MetricsSum => "raw_otel_metrics_sum",
        /// OTLP gauge metric points.
        MetricsGauge => "raw_otel_metrics_gauge",
        /// OTLP histogram metric points.
        MetricsHistogram => "raw_otel_metrics_histogram",
        /// OTLP exponential histogram metric points.
        MetricsExponentialHistogram => "raw_otel_metrics_exponential_histogram",
        /// OTLP summary metric points.
        MetricsSummary => "raw_otel_metrics_summary",
    }
}

/// The raw row a core row came from: its table, `_block_number` and `_block_offset`.
/// Stored as `raw_ref Tuple(table LowCardinality(String), block UInt64, offset UInt64)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RawRef {
    /// The raw table.
    pub table: RawTable,
    /// The row's `_block_number`.
    pub block: u64,
    /// The row's `_block_offset`.
    pub offset: u64,
}
