//! The stored slow thresholds: the link loop's `core.slow_thresholds` consumer writes one batch
//! per UTC day with scry-query's rule, and no row type does.

use crate::Column;

/// The stored slow thresholds' ClickHouse table.
pub const SLOW_THRESHOLD_TABLE: &str = "core_slow_threshold";

/// [`SLOW_THRESHOLD_TABLE`]'s columns with their data classes, in table order: a threshold's
/// model or tool name is metadata, as on the call line or step it is read from.
pub const SLOW_THRESHOLD_COLUMNS: &[Column] = &[
    Column::meta("tenant_id"),
    Column::meta("day"),
    Column::meta("linker_version"),
    Column::meta("generation"),
    Column::meta("kind"),
    Column::meta("harness"),
    Column::meta("name"),
    Column::meta("p95_ms"),
    Column::meta("samples"),
];
