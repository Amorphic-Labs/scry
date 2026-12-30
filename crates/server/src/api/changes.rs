//! changes' endpoint `GET /changes`: the harness versions and models hosts switched to in a range,
//! which the time charts mark.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use chrono::{DateTime, Utc};
use scry_feature_changes::{self as changes, CHANGES_MAX, ChangeKind, ChangeMarkerRow};
use scry_schema::HarnessKind;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};

use super::{ListRange, Params, RangeParams};
use crate::caller::Caller;
use crate::{App, Problem};

/// The change markers of a range, the earliest first.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ChangeMarkerList {
    /// At most 500, the latest when the range holds more.
    pub(crate) markers: Vec<ChangeMarker>,
    /// Whether the range holds more markers than the list.
    pub(crate) is_truncated: bool,
}

// The cap the docs state, which the OpenAPI document carries.
const _: () = assert!(CHANGES_MAX == 500);

/// One harness version or model that hosts switched to: a host's first call with it in a later
/// session than its first one. A host's first session and a return to a value it used before mark
/// nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct ChangeMarker {
    /// The first host's switch, which the marker sits at.
    pub(crate) at: DateTime<Utc>,
    /// The harness, such as `codex`.
    pub(crate) harness: String,
    /// What changed.
    pub(crate) change: ChangedValue,
    /// Every host that switched before the range's end, the earliest first.
    pub(crate) hosts: Vec<HostSwitch>,
}

/// The value a marker's hosts switched to, with the facts its kind has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum ChangedValue {
    /// The version the harness stamps on its records.
    HarnessVersion {
        /// The version switched to, such as `0.172.0`.
        version: String,
        /// The version the first host started using last before: the one it ran before, unless
        /// it rolled back in between.
        previous: String,
    },
    /// A model the harness called: the one that served a call, else the one asked for.
    Model {
        /// The model, such as `gpt-5.5`.
        model: String,
    },
}

/// One host's switch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct HostSwitch {
    /// The host's id, as its agent generated it.
    pub(crate) host: String,
    /// The name its agent last reported for it; null when it reported none.
    #[schema(required = true)]
    pub(crate) name: Option<String>,
    /// Its first call with the new value.
    pub(crate) at: DateTime<Utc>,
}

/// Which change markers to list.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ChangeMarkersParams {
    /// Only this harness's markers, such as `codex`; every harness's when absent.
    #[param(value_type = Option<String>)]
    pub(crate) harness: Option<HarnessKind>,
}

impl From<ChangeMarkerRow> for ChangeMarker {
    fn from(
        ChangeMarkerRow {
            kind,
            harness,
            value,
            previous,
            at,
            hosts,
        }: ChangeMarkerRow,
    ) -> Self {
        Self {
            at,
            harness: harness.as_str().to_owned(),
            change: match kind {
                ChangeKind::HarnessVersion => ChangedValue::HarnessVersion {
                    version: value,
                    previous,
                },
                ChangeKind::Model => ChangedValue::Model { model: value },
            },
            hosts: hosts
                .into_iter()
                .map(|changes::HostSwitch { host, name, at }| HostSwitch {
                    host: host.to_string(),
                    name: name.map(String::from),
                    at,
                })
                .collect(),
        }
    }
}

/// Lists the harness versions and models hosts switched to in the range, each at the first host's
/// switch.
#[utoipa::path(
    get,
    path = "/api/v0/changes",
    tag = "changes",
    params(RangeParams, ChangeMarkersParams),
    responses(
        (status = 200, description = "The range's change markers", body = ChangeMarkerList),
        (status = 400, description = "A parameter doesn't parse", body = Problem, content_type = "application/problem+json"),
        (status = 500, description = "The query failed", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "ClickHouse is busy: send the request again after its `retry_after` seconds", body = Problem, content_type = "application/problem+json"),
    )
)]
pub(crate) async fn change_markers(
    State(app): State<Arc<App>>,
    caller: Caller,
    Params(ChangeMarkersParams { harness }): Params<ChangeMarkersParams>,
    ListRange(range): ListRange,
) -> Result<Json<ChangeMarkerList>, Problem> {
    app.reader_tenant(caller).await?;
    let rows = app
        .stores
        .clickhouse
        .fetch(&changes::changes(range, harness.as_ref()))
        .await
        .map_err(Problem::internal)?;
    let changes::ChangeMarkerList {
        markers,
        is_truncated,
    } = changes::ChangeMarkerList::from_read(rows);
    Ok(Json(ChangeMarkerList {
        markers: markers.into_iter().map(ChangeMarker::from).collect(),
        is_truncated,
    }))
}

#[cfg(test)]
mod tests {
    use scry_schema::HostId;
    use serde_json::json;

    use super::*;

    #[test]
    fn a_marker_sends_its_kinds_own_facts() {
        let at: DateTime<Utc> = "2026-01-12T00:00:00Z".parse().expect("an RFC 3339 time");
        let host = "00000000-0000-4000-8000-000000000001";
        let row = |kind, previous: &str| ChangeMarkerRow {
            kind,
            harness: HarnessKind::Codex,
            value: "next".to_owned(),
            previous: previous.to_owned(),
            at,
            hosts: vec![changes::HostSwitch {
                host: host.parse::<HostId>().expect("a host id"),
                name: Some("atlas".parse().expect("a host name")),
                at,
            }],
        };
        let sent = |row| serde_json::to_value(ChangeMarker::from(row)).expect("serializes");
        let hosts = json!([{ "host": host, "name": "atlas", "at": "2026-01-12T00:00:00Z" }]);
        assert_eq!(
            sent(row(ChangeKind::HarnessVersion, "last")),
            json!({
                "at": "2026-01-12T00:00:00Z",
                "harness": "codex",
                "change": { "kind": "harness_version", "version": "next", "previous": "last" },
                "hosts": hosts,
            })
        );
        assert_eq!(
            sent(row(ChangeKind::Model, "last"))["change"],
            json!({ "kind": "model", "model": "next" })
        );
    }
}
