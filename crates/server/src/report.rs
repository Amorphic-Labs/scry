//! The server's own metrics: every 30 s it sends each failing loop's failed passes in a row, the
//! CPU and memory of each part of scry, the stores' memory, disk and connections, and the raw
//! tables' ingest lag to the agent's OTLP/gRPC receiver, with `service.name` `scry.server`, so
//! they reach raw on stream `scry.server` as the agent's and the collector's own metrics do. A
//! report the agent doesn't take is not resent: the next one carries the same readings, and loses
//! the ingest lag of the rows the lost one read.

mod parts;

use std::error::Error;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use opentelemetry_proto::tonic::collector::metrics::v1::ExportMetricsServiceRequest;
use opentelemetry_proto::tonic::collector::metrics::v1::metrics_service_client::MetricsServiceClient;
use opentelemetry_proto::tonic::common::v1::{AnyValue, KeyValue, any_value};
use opentelemetry_proto::tonic::metrics::v1::{
    self, Metric, NumberDataPoint, ResourceMetrics, ScopeMetrics, metric, number_data_point,
};
use opentelemetry_proto::tonic::resource::v1::Resource;
use scry_pipeline::envelope::{
    Build, SERVER_CLICKHOUSE_DISK_BYTES, SERVER_CLICKHOUSE_MEMORY_BYTES,
    SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES, SERVER_CLICKHOUSE_MERGES, SERVER_CLICKHOUSE_PARTS,
    SERVER_CLICKHOUSE_PATCH_BYTES_MAX, SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES,
    SERVER_INGEST_LAG_P50_MS, SERVER_INGEST_LAG_P95_MS, SERVER_INGEST_RECORDS,
    SERVER_INGEST_STREAM, SERVER_INGEST_TABLE, SERVER_LAYER, SERVER_LOOP,
    SERVER_LOOP_FAILED_PASSES, SERVER_PART, SERVER_PART_CPU_CORES, SERVER_PART_MEMORY_BYTES,
    SERVER_PART_MEMORY_LIMIT_BYTES, SERVER_PART_UNREAD, SERVER_POSTGRES_BYTES,
    SERVER_POSTGRES_POOL_CONNECTIONS, SERVER_POSTGRES_POOL_MAX, SERVER_STREAM,
    SERVER_UNREAD_REASON, SERVICE_NAME, SERVICE_VERSION,
};
use scry_store::server::pipeline_health::{
    ClickHouseMemory, ClickHouseStorage, IngestLag, LagHeads, PoolUsage,
};
use scry_store::{ClickHouse, ClickHouseError};
use thiserror::Error;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tonic::Status;
use tonic::transport::{Channel, Endpoint};
use tracing::{Instrument as _, debug, info_span};

use self::parts::{CGROUP_ROOT, CpuClocks, Part, PartUsage, UnreadReason, read_parts};
pub use self::parts::{ContainerId, ContainerIds, InvalidContainerIdError};
use crate::failures::LoopKey;
use crate::repeat::{IdleWait, Progress, repeat};
use crate::{App, ServerConfig};

/// How often the server reports: often enough that the 120 s its gauges' built-in monitors read
/// hold a report after one is lost, and no more, since each report costs a pass of every loop that
/// reads it.
const REPORT_INTERVAL: Duration = Duration::from_secs(30);

/// How long each step of a report may take: its reads, which run at once, then sending.
const REPORT_DEADLINE: Duration = Duration::from_secs(5);

/// A report that didn't reach the agent.
#[derive(Debug, Error)]
enum ReportError {
    /// The agent refused the report or didn't answer in time.
    #[error("the agent did not take the server's report")]
    Send(#[source] Status),
}

/// Starts the report loop on `tracker`, sending to the agent's receiver at `config.report_to`
/// every [`REPORT_INTERVAL`] until `cancel`; starts nothing when `config` names no receiver.
pub(crate) fn spawn(
    app: &Arc<App>,
    config: &ServerConfig,
    tracker: &TaskTracker,
    cancel: &CancellationToken,
) {
    let Some(agent) = config.report_to else {
        return;
    };
    let channel = Endpoint::from_shared(format!("http://{agent}"))
        .expect("a socket address is a valid URI")
        .connect_timeout(REPORT_DEADLINE)
        .timeout(REPORT_DEADLINE)
        .connect_lazy();
    let (app, client) = (Arc::clone(app), MetricsServiceClient::new(channel));
    let containers = Arc::new(config.containers.clone());
    let clocks = Arc::new(Mutex::new(CpuClocks::default()));
    let lag_heads = Arc::new(Mutex::new(LagHeads::default()));
    let looped = repeat(
        cancel.clone(),
        REPORT_INTERVAL,
        IdleWait::Poll,
        move || {
            let (app, client) = (Arc::clone(&app), client.clone());
            let (containers, clocks) = (Arc::clone(&containers), Arc::clone(&clocks));
            let lag_heads = Arc::clone(&lag_heads);
            async move {
                send_report(&app, containers, &clocks, &lag_heads, client).await?;
                Ok::<_, ReportError>(Progress::Idle)
            }
        },
        // `repeat` logs a failed report; the next carries the same readings.
        |_| {},
    );
    tracker.spawn(looped.instrument(info_span!("report")));
}

/// Reads the server's metrics now and sends them in one request: the parts' resource use of
/// `containers` and this process, their cores measured against `clocks`, which keeps each part's
/// CPU time for the next report, and the ingest lag of the raw rows inserted since `lag_heads`.
async fn send_report(
    app: &App,
    containers: Arc<ContainerIds>,
    clocks: &Mutex<CpuClocks>,
    lag_heads: &Mutex<LagHeads>,
    mut client: MetricsServiceClient<Channel>,
) -> Result<(), ReportError> {
    let stores = &app.stores;
    // Each read has its own deadline, so one that fails or hangs leaves out only its points.
    let (clickhouse_memory, clickhouse_storage, postgres_bytes, parts, ingest_lag) = tokio::join!(
        read_clickhouse_memory(&stores.clickhouse),
        within_deadline("ClickHouse's storage", stores.clickhouse.read_storage()),
        within_deadline("Postgres's size", stores.postgres.read_database_bytes()),
        within_deadline(
            "the parts' resource use",
            tokio::task::spawn_blocking(move || {
                #[expect(
                    clippy::disallowed_methods,
                    reason = "a part's cores are its CPU time over the wall time between reports"
                )]
                let at = Instant::now();
                (at, read_parts(&containers, Path::new(CGROUP_ROOT)))
            })
        ),
        take_ingest_lag(&stores.clickhouse, lag_heads),
    );
    let readings = Readings {
        failed_passes: app.failures.failed_passes(),
        clickhouse_memory,
        clickhouse_storage,
        postgres_bytes,
        postgres_pool: stores.postgres.pool_usage(),
        parts: parts.map_or_else(Vec::new, |(at, usages)| {
            part_figures(&mut clocks.lock().expect("not poisoned"), at, usages)
        }),
        ingest_lag,
    };
    let metrics = metrics(&readings, now_unix_nanos());
    let request = ExportMetricsServiceRequest {
        resource_metrics: vec![ResourceMetrics {
            resource: Some(report_resource(app.build)),
            scope_metrics: vec![ScopeMetrics {
                metrics,
                ..ScopeMetrics::default()
            }],
            ..ResourceMetrics::default()
        }],
    };
    client.export(request).await.map_err(ReportError::Send)?;
    Ok(())
}

/// ClickHouse's memory now; `None` when ClickHouse refuses or fails the read, or doesn't answer
/// within [`REPORT_DEADLINE`], so the pipeline loops' failed passes, which need no ClickHouse,
/// still go.
async fn read_clickhouse_memory(clickhouse: &ClickHouse) -> Option<ClickHouseMemory> {
    within_deadline("ClickHouse's memory", clickhouse.read_memory())
        .await
        .flatten()
}

/// What `read` gives within [`REPORT_DEADLINE`]; `None` when it fails or takes longer, so the
/// report goes without `figure`.
async fn within_deadline<T, E: Error + 'static>(
    figure: &'static str,
    read: impl Future<Output = Result<T, E>>,
) -> Option<T> {
    match tokio::time::timeout(REPORT_DEADLINE, read).await {
        Ok(Ok(value)) => Some(value),
        Ok(Err(error)) => {
            debug!(
                figure,
                error = &error as &dyn Error,
                "the report goes without a figure"
            );
            None
        }
        Err(_) => {
            debug!(
                figure,
                "the report goes without a figure, which took too long to read"
            );
            None
        }
    }
}

/// The ingest lag per stream of each raw table's rows inserted since the last call, moving
/// `lag_heads` to the heads read now; empty on the first call. A table whose read fails, or that
/// the deadline cuts off, goes without points, and its rows aren't read again.
async fn take_ingest_lag(clickhouse: &ClickHouse, lag_heads: &Mutex<LagHeads>) -> Vec<IngestLag> {
    let mut lags = Vec::new();
    let read = async {
        let heads = clickhouse.read_heads().await?;
        let ranges = lag_heads.lock().expect("not poisoned").advance(&heads);
        for blocks in ranges {
            match clickhouse.read_ingest_lag(blocks).await {
                Ok(streams) => lags.extend(streams),
                Err(error) => debug!(
                    table = blocks.table().as_str(),
                    error = &error as &dyn Error,
                    "the report goes without a raw table's ingest lag"
                ),
            }
        }
        Ok::<_, ClickHouseError>(())
    };
    // One deadline for every table, which keeps the tables read before it passed.
    within_deadline("the raw tables' ingest lag", read).await;
    lags
}

/// Each part's figures from `usages`, read at `at`, with its cores since `clocks` last read it.
fn part_figures(
    clocks: &mut CpuClocks,
    at: Instant,
    usages: [(Part, Result<PartUsage, UnreadReason>); 4],
) -> Vec<(Part, Result<PartFigures, UnreadReason>)> {
    let mut figures = Vec::with_capacity(usages.len());
    for (part, usage) in usages {
        let read = usage.map(|usage| PartFigures {
            cpu_cores: clocks.advance(part, usage, at),
            memory_bytes: usage.memory_bytes,
            memory_limit_bytes: usage.memory_limit_bytes,
        });
        figures.push((part, read));
    }
    figures
}

/// What one report read; a store read that failed or took too long is `None`.
#[derive(Debug)]
struct Readings {
    /// Each failing loop's failed passes in a row.
    failed_passes: Vec<(LoopKey, u64)>,
    clickhouse_memory: Option<ClickHouseMemory>,
    clickhouse_storage: Option<ClickHouseStorage>,
    postgres_bytes: Option<u64>,
    postgres_pool: PoolUsage,
    /// Each part's figures, or why it went unread; empty when the read took too long.
    parts: Vec<(Part, Result<PartFigures, UnreadReason>)>,
    /// Each stream's ingest lag in each raw table that took rows since the report before.
    ingest_lag: Vec<IngestLag>,
}

/// One part's figures in a report.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PartFigures {
    /// The cores it used since the report before; `None` on its first reading, or after a restart
    /// (a new cgroup folder, or CPU time that went backwards).
    cpu_cores: Option<f64>,
    memory_bytes: u64,
    /// A container's limit; `None` for scry, or for a container without one.
    memory_limit_bytes: Option<u64>,
}

/// A gauge of the report, which goes out when it has a point.
struct Gauge {
    name: &'static str,
    unit: &'static str,
    points: Vec<NumberDataPoint>,
}

/// A point of `value` with `attributes` at `now_unix_nanos`.
fn point(
    now_unix_nanos: u64,
    value: number_data_point::Value,
    attributes: Vec<KeyValue>,
) -> NumberDataPoint {
    NumberDataPoint {
        attributes,
        time_unix_nano: now_unix_nanos,
        value: Some(value),
        ..NumberDataPoint::default()
    }
}

/// `value` as an integer point's value.
fn int(value: u64) -> number_data_point::Value {
    number_data_point::Value::AsInt(i64::try_from(value).unwrap_or(i64::MAX))
}

/// The report of `readings` at `now_unix_nanos`: a gauge for each figure that has a point.
fn metrics(readings: &Readings, now_unix_nanos: u64) -> Vec<Metric> {
    let Readings {
        failed_passes,
        clickhouse_memory,
        clickhouse_storage,
        postgres_bytes,
        postgres_pool,
        parts,
        ingest_lag,
    } = readings;
    let point = |value, attributes| point(now_unix_nanos, value, attributes);

    let gauges: [Gauge; 6] = [
        Gauge {
            name: SERVER_LOOP_FAILED_PASSES,
            unit: "{pass}",
            points: failed_passes
                .iter()
                .map(|(key, passes)| {
                    let pipeline_loop = string_attribute(SERVER_LOOP, &key.to_string());
                    point(int(*passes), vec![pipeline_loop])
                })
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_MEMORY_BYTES,
            unit: "By",
            points: clickhouse_memory
                .iter()
                .map(|memory| point(int(memory.used_bytes), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES,
            unit: "By",
            points: clickhouse_memory
                .and_then(|memory| memory.limit_bytes)
                .into_iter()
                .map(|limit| point(int(limit), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_POSTGRES_BYTES,
            unit: "By",
            points: postgres_bytes
                .iter()
                .map(|bytes| point(int(*bytes), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_POSTGRES_POOL_CONNECTIONS,
            unit: "{connection}",
            points: vec![point(int(postgres_pool.open.into()), Vec::new())],
        },
        Gauge {
            name: SERVER_POSTGRES_POOL_MAX,
            unit: "{connection}",
            points: vec![point(int(postgres_pool.max.into()), Vec::new())],
        },
    ];
    gauges
        .into_iter()
        .chain(storage_gauges(clickhouse_storage.as_ref(), now_unix_nanos))
        .chain(part_gauges(parts, now_unix_nanos))
        .chain(ingest_lag_gauges(ingest_lag, now_unix_nanos))
        .filter(|gauge| !gauge.points.is_empty())
        .map(|Gauge { name, unit, points }| Metric {
            name: name.to_owned(),
            unit: unit.to_owned(),
            data: Some(metric::Data::Gauge(v1::Gauge {
                data_points: points,
            })),
            ..Metric::default()
        })
        .collect()
}

/// The gauges of ClickHouse's storage at `now_unix_nanos`, none of them with a point when it
/// went unread.
fn storage_gauges(storage: Option<&ClickHouseStorage>, now_unix_nanos: u64) -> [Gauge; 5] {
    let point = |value, attributes| point(now_unix_nanos, value, attributes);
    [
        Gauge {
            name: SERVER_CLICKHOUSE_DISK_BYTES,
            unit: "By",
            points: storage
                .iter()
                .flat_map(|storage| &storage.disk_bytes)
                .map(|(layer, bytes)| {
                    let layer = string_attribute(SERVER_LAYER, layer.as_str());
                    point(int(*bytes), vec![layer])
                })
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_PARTS,
            unit: "{part}",
            points: storage
                .iter()
                .map(|storage| point(int(storage.data_part_count), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_MERGES,
            unit: "{merge}",
            points: storage
                .iter()
                .map(|storage| point(int(storage.merge_count), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_PATCH_BYTES_MAX,
            unit: "By",
            points: storage
                .iter()
                .map(|storage| point(int(storage.patch_bytes_max), Vec::new()))
                .collect(),
        },
        Gauge {
            name: SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES,
            unit: "By",
            points: storage
                .iter()
                .filter_map(|storage| storage.patch_limit_bytes)
                .map(|limit| point(int(limit), Vec::new()))
                .collect(),
        },
    ]
}

/// The gauges of each stream's ingest lag in each raw table at `now_unix_nanos`.
fn ingest_lag_gauges(ingest_lag: &[IngestLag], now_unix_nanos: u64) -> [Gauge; 3] {
    let points = |value: fn(&IngestLag) -> number_data_point::Value| {
        ingest_lag
            .iter()
            .map(|lag| {
                let attributes = vec![
                    string_attribute(SERVER_INGEST_STREAM, lag.stream.as_str()),
                    string_attribute(SERVER_INGEST_TABLE, lag.table.as_str()),
                ];
                point(now_unix_nanos, value(lag), attributes)
            })
            .collect()
    };
    [
        Gauge {
            name: SERVER_INGEST_LAG_P50_MS,
            unit: "ms",
            points: points(|lag| number_data_point::Value::AsInt(lag.p50_ms)),
        },
        Gauge {
            name: SERVER_INGEST_LAG_P95_MS,
            unit: "ms",
            points: points(|lag| number_data_point::Value::AsInt(lag.p95_ms)),
        },
        Gauge {
            name: SERVER_INGEST_RECORDS,
            unit: "{record}",
            points: points(|lag| int(lag.records)),
        },
    ]
}

/// The gauges of `parts`' figures at `now_unix_nanos`, and of the parts that went unread.
fn part_gauges(
    parts: &[(Part, Result<PartFigures, UnreadReason>)],
    now_unix_nanos: u64,
) -> [Gauge; 4] {
    let point = |value, attributes| point(now_unix_nanos, value, attributes);
    let of_part = |part: Part| vec![string_attribute(SERVER_PART, part.as_str())];
    let read = || {
        parts
            .iter()
            .filter_map(|(part, figures)| Some((*part, figures.as_ref().ok()?)))
    };
    [
        Gauge {
            name: SERVER_PART_CPU_CORES,
            unit: "{cpu}",
            points: read()
                .filter_map(|(part, figures)| {
                    let cores = number_data_point::Value::AsDouble(figures.cpu_cores?);
                    Some(point(cores, of_part(part)))
                })
                .collect(),
        },
        Gauge {
            name: SERVER_PART_MEMORY_BYTES,
            unit: "By",
            points: read()
                .map(|(part, figures)| point(int(figures.memory_bytes), of_part(part)))
                .collect(),
        },
        Gauge {
            name: SERVER_PART_MEMORY_LIMIT_BYTES,
            unit: "By",
            points: read()
                .filter_map(|(part, figures)| {
                    Some(point(int(figures.memory_limit_bytes?), of_part(part)))
                })
                .collect(),
        },
        Gauge {
            name: SERVER_PART_UNREAD,
            unit: "1",
            points: parts
                .iter()
                .filter_map(|(part, figures)| {
                    let reason = figures.as_ref().err()?;
                    let mut attributes = of_part(*part);
                    attributes.push(string_attribute(SERVER_UNREAD_REASON, reason.as_str()));
                    Some(point(int(1), attributes))
                })
                .collect(),
        },
    ]
}

/// The resource of the server's reports: its stream, and the commit it was built from, if any.
fn report_resource(build: Option<Build>) -> Resource {
    Resource {
        attributes: std::iter::once(string_attribute(SERVICE_NAME, SERVER_STREAM))
            .chain(build.map(|build| string_attribute(SERVICE_VERSION, build.as_str())))
            .collect(),
        ..Resource::default()
    }
}

fn string_attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_owned())),
        }),
        ..KeyValue::default()
    }
}

/// The server's clock, in nanoseconds since the Unix epoch.
#[expect(
    clippy::disallowed_methods,
    reason = "a report's points are read at the server's clock; no row depends on it"
)]
fn now_unix_nanos() -> u64 {
    chrono::Utc::now()
        .timestamp_nanos_opt()
        .and_then(|nanos| u64::try_from(nanos).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use number_data_point::Value::{AsDouble, AsInt};
    use scry_schema::RawTable;
    use scry_store::server::pipeline_health::TableLayer;
    use scry_store::test_util::{DedicatedDatabase, TestStores};
    use scry_store::{
        ClickHouseConfig, CursorKey, DatabaseName, Password, Target, core_migrations,
    };
    use tokio::net::TcpListener;

    use super::*;

    /// A gauge's points as their attributes and value.
    type PointsSeen<'a> = Vec<(Vec<(&'a str, &'a str)>, number_data_point::Value)>;

    /// Each gauge of `metrics` as its name, unit and points, each read at time 20.
    fn named_points(metrics: &[Metric]) -> Vec<(&str, &str, PointsSeen<'_>)> {
        metrics
            .iter()
            .map(|metric| {
                let Some(metric::Data::Gauge(gauge)) = &metric.data else {
                    panic!("a gauge");
                };
                let points = gauge
                    .data_points
                    .iter()
                    .map(|point| {
                        let attributes = point
                            .attributes
                            .iter()
                            .map(|attribute| {
                                let Some(any_value::Value::StringValue(text)) = attribute
                                    .value
                                    .as_ref()
                                    .and_then(|value| value.value.as_ref())
                                else {
                                    panic!("a string attribute");
                                };
                                (attribute.key.as_str(), text.as_str())
                            })
                            .collect();
                        assert_eq!(point.time_unix_nano, 20);
                        (attributes, point.value.expect("a value"))
                    })
                    .collect();
                (metric.name.as_str(), metric.unit.as_str(), points)
            })
            .collect()
    }

    /// A report that read nothing but its pool, which has 2 of 10 connections open.
    fn nothing_read() -> Readings {
        Readings {
            failed_passes: Vec::new(),
            clickhouse_memory: None,
            clickhouse_storage: None,
            postgres_bytes: None,
            postgres_pool: PoolUsage { open: 2, max: 10 },
            parts: Vec::new(),
            ingest_lag: Vec::new(),
        }
    }

    /// The names of `readings`' gauges.
    fn names(readings: &Readings) -> Vec<String> {
        metrics(readings, 20)
            .into_iter()
            .map(|metric| metric.name)
            .collect()
    }

    #[test]
    fn a_report_states_the_servers_build_when_it_has_one() {
        assert_eq!(
            report_resource(Some(Build::new("0123abc-dirty"))).attributes,
            [
                string_attribute("service.name", "scry.server"),
                string_attribute("service.version", "0123abc-dirty"),
            ]
        );
        assert_eq!(
            report_resource(None).attributes,
            [string_attribute("service.name", "scry.server")]
        );
    }

    #[test]
    fn a_report_names_each_loop_and_clickhouses_memory_and_cap() {
        let key = CursorKey::Scan {
            owner: "claude-code".parse().expect("valid id"),
            table: RawTable::Logs,
        };
        let memory = ClickHouseMemory {
            used_bytes: 7,
            limit_bytes: Some(10),
        };
        let readings = Readings {
            failed_passes: vec![(LoopKey::Cursor(key), 2)],
            clickhouse_memory: Some(memory),
            ..nothing_read()
        };
        assert_eq!(
            named_points(&metrics(&readings, 20))[..3],
            [
                (
                    SERVER_LOOP_FAILED_PASSES,
                    "{pass}",
                    vec![(
                        vec![("loop", "claude-code/scan raw_otel_logs live")],
                        AsInt(2)
                    )]
                ),
                (
                    SERVER_CLICKHOUSE_MEMORY_BYTES,
                    "By",
                    vec![(vec![], AsInt(7))]
                ),
                (
                    SERVER_CLICKHOUSE_MEMORY_LIMIT_BYTES,
                    "By",
                    vec![(vec![], AsInt(10))]
                ),
            ]
        );

        // No cursor has ended a pass, ClickHouse sets no cap, and then refuses the read: only
        // the pool, which needs no read, still reports.
        let pool = [SERVER_POSTGRES_POOL_CONNECTIONS, SERVER_POSTGRES_POOL_MAX];
        let uncapped = Readings {
            clickhouse_memory: Some(ClickHouseMemory {
                limit_bytes: None,
                ..memory
            }),
            ..nothing_read()
        };
        assert_eq!(
            names(&uncapped),
            [SERVER_CLICKHOUSE_MEMORY_BYTES, pool[0], pool[1]]
        );
        assert_eq!(names(&nothing_read()), pool);
    }

    #[test]
    fn a_report_names_the_stores_storage() {
        let readings = Readings {
            clickhouse_storage: Some(ClickHouseStorage {
                disk_bytes: [(TableLayer::Raw, 300), (TableLayer::Content, 40)].into(),
                data_part_count: 12,
                merge_count: 1,
                patch_bytes_max: 7,
                patch_limit_bytes: Some(30),
            }),
            postgres_bytes: Some(9),
            ..nothing_read()
        };
        let none = Vec::new;
        assert_eq!(
            named_points(&metrics(&readings, 20)),
            [
                (SERVER_POSTGRES_BYTES, "By", vec![(none(), AsInt(9))]),
                (
                    SERVER_POSTGRES_POOL_CONNECTIONS,
                    "{connection}",
                    vec![(none(), AsInt(2))]
                ),
                (
                    SERVER_POSTGRES_POOL_MAX,
                    "{connection}",
                    vec![(none(), AsInt(10))]
                ),
                (
                    SERVER_CLICKHOUSE_DISK_BYTES,
                    "By",
                    vec![
                        (vec![("layer", "raw")], AsInt(300)),
                        (vec![("layer", "content")], AsInt(40)),
                    ]
                ),
                (SERVER_CLICKHOUSE_PARTS, "{part}", vec![(none(), AsInt(12))]),
                (
                    SERVER_CLICKHOUSE_MERGES,
                    "{merge}",
                    vec![(none(), AsInt(1))]
                ),
                (
                    SERVER_CLICKHOUSE_PATCH_BYTES_MAX,
                    "By",
                    vec![(none(), AsInt(7))]
                ),
                (
                    SERVER_CLICKHOUSE_PATCH_LIMIT_BYTES,
                    "By",
                    vec![(none(), AsInt(30))]
                ),
            ]
        );
    }

    #[test]
    fn a_report_names_each_parts_figures_or_why_it_went_unread() {
        let readings = Readings {
            parts: vec![
                (
                    Part::Scry,
                    Ok(PartFigures {
                        cpu_cores: Some(0.5),
                        memory_bytes: 100,
                        memory_limit_bytes: None,
                    }),
                ),
                // Its first reading, which has no cores yet.
                (
                    Part::Collector,
                    Ok(PartFigures {
                        cpu_cores: None,
                        memory_bytes: 50,
                        memory_limit_bytes: Some(512),
                    }),
                ),
                (Part::ClickHouse, Err(UnreadReason::NoCgroup)),
                (Part::Postgres, Err(UnreadReason::NotRunning)),
            ],
            ..nothing_read()
        };
        // The pool needs no read, so it comes first.
        assert_eq!(
            named_points(&metrics(&readings, 20))[2..],
            [
                (
                    SERVER_PART_CPU_CORES,
                    "{cpu}",
                    vec![(vec![("part", "scry")], AsDouble(0.5))]
                ),
                (
                    SERVER_PART_MEMORY_BYTES,
                    "By",
                    vec![
                        (vec![("part", "scry")], AsInt(100)),
                        (vec![("part", "collector")], AsInt(50)),
                    ]
                ),
                (
                    SERVER_PART_MEMORY_LIMIT_BYTES,
                    "By",
                    vec![(vec![("part", "collector")], AsInt(512))]
                ),
                (
                    SERVER_PART_UNREAD,
                    "1",
                    vec![
                        (
                            vec![("part", "clickhouse"), ("reason", "no_cgroup")],
                            AsInt(1)
                        ),
                        (
                            vec![("part", "postgres"), ("reason", "not_running")],
                            AsInt(1)
                        ),
                    ]
                ),
            ]
        );
    }

    #[test]
    fn a_report_names_each_streams_ingest_lag_by_its_raw_table() {
        let lag = |table, stream: &str, p50_ms, p95_ms, records| IngestLag {
            table,
            stream: stream.parse().expect("a valid stream"),
            p50_ms,
            p95_ms,
            records,
        };
        let readings = Readings {
            ingest_lag: vec![
                lag(RawTable::Logs, "claude-code.otel", 120, 900, 40),
                lag(RawTable::Traces, "claude-code.otel", -5, 30, 2),
            ],
            ..nothing_read()
        };
        let logs = vec![("stream", "claude-code.otel"), ("table", "raw_otel_logs")];
        let traces = vec![("stream", "claude-code.otel"), ("table", "raw_otel_traces")];
        assert_eq!(
            named_points(&metrics(&readings, 20))[2..],
            [
                (
                    SERVER_INGEST_LAG_P50_MS,
                    "ms",
                    vec![(logs.clone(), AsInt(120)), (traces.clone(), AsInt(-5))]
                ),
                (
                    SERVER_INGEST_LAG_P95_MS,
                    "ms",
                    vec![(logs.clone(), AsInt(900)), (traces.clone(), AsInt(30))]
                ),
                (
                    SERVER_INGEST_RECORDS,
                    "{record}",
                    vec![(logs, AsInt(40)), (traces, AsInt(2))]
                ),
            ]
        );
    }

    #[test]
    fn a_parts_cores_start_on_its_second_reading() {
        let mut clocks = CpuClocks::default();
        #[expect(
            clippy::disallowed_methods,
            reason = "any instant serves; the readings are offsets from it"
        )]
        let start = Instant::now();
        let usage = |cpu_seconds| PartUsage {
            cpu: Duration::from_secs(cpu_seconds),
            memory_bytes: 1,
            memory_limit_bytes: None,
            cgroup_inode: None,
        };
        let read = |clocks: &mut CpuClocks, at, cpu_seconds| {
            part_figures(
                clocks,
                at,
                [
                    (Part::Scry, Ok(usage(cpu_seconds))),
                    (Part::Collector, Err(UnreadReason::NoCgroup)),
                    (Part::ClickHouse, Err(UnreadReason::NoCgroup)),
                    (Part::Postgres, Err(UnreadReason::NoCgroup)),
                ],
            )
        };
        let cores = |figures: &[(Part, Result<PartFigures, UnreadReason>)]| {
            figures[0].1.expect("read").cpu_cores
        };
        assert_eq!(cores(&read(&mut clocks, start, 1)), None);
        let later = start + Duration::from_secs(10);
        assert_eq!(cores(&read(&mut clocks, later, 6)), Some(0.5));
    }

    // Nanoseconds, not seconds or milliseconds, and never the 0 a failed read gives.
    #[test]
    fn the_servers_clock_reads_in_nanoseconds_since_the_epoch() {
        // 2023-11-14 22:13:20 UTC, before any report this code sends.
        assert!(now_unix_nanos() > 1_700_000_000_000_000_000);
    }

    /// A client of a ClickHouse at `address`.
    fn clickhouse_at(address: SocketAddr) -> ClickHouse {
        ClickHouse::new(
            &ClickHouseConfig {
                url: format!("http://{address}"),
                user: "scry".to_owned(),
                password: Password::new(""),
                reader_password: Password::new(""),
                feature_password: Password::new(""),
                postgres_host: "postgres".to_owned(),
                postgres_port: 5432,
            },
            DatabaseName::for_target(&Target::Install),
        )
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn ingest_lag_reads_the_rows_since_the_report_before_and_goes_without_a_failed_table() {
        let database = DedicatedDatabase::new("ingest-lag");
        let TestStores { clickhouse, .. } =
            TestStores::migrated((*database).clone(), &[core_migrations()]).await;
        let client = crate::stored_tests::client_on(&database);
        let run = |sql: &'static str| async {
            client.query(sql).execute().await.expect("runs");
        };
        // A log 2 s old, and a span that ended 2 s ago after 8 s.
        let insert_log = || {
            run("INSERT INTO raw_otel_logs (Timestamp, ResourceAttributes) \
                 SELECT now64(9) - toIntervalSecond(2), map('scry.stream', 'test.lag')")
        };
        let insert_span = || {
            run(
                "INSERT INTO raw_otel_traces (Timestamp, Duration, ResourceAttributes) \
                 SELECT now64(9) - toIntervalSecond(10), 8000000000, \
                    map('scry.stream', 'test.lag')",
            )
        };
        let lag_heads = Mutex::new(LagHeads::default());
        let read = || take_ingest_lag(&clickhouse, &lag_heads);
        let tables = |lags: &[IngestLag]| -> Vec<(RawTable, u64)> {
            lags.iter().map(|lag| (lag.table, lag.records)).collect()
        };

        // The first report reads none of the rows already there.
        insert_log().await;
        assert_eq!(read().await, []);

        // The next reads only the rows inserted since, each about 2 s late.
        insert_log().await;
        insert_span().await;
        let lags = read().await;
        assert_eq!(tables(&lags), [(RawTable::Logs, 1), (RawTable::Traces, 1)]);
        for lag in &lags {
            assert_eq!(lag.stream.as_str(), "test.lag");
            assert!((2000..5000).contains(&lag.p50_ms), "{lag:?}");
            assert!((2000..5000).contains(&lag.p95_ms), "{lag:?}");
        }

        // Without an insert time, the logs' read fails and the spans' still reports.
        run("ALTER TABLE raw_otel_logs DROP COLUMN InsertTime").await;
        insert_log().await;
        insert_span().await;
        assert_eq!(tables(&read().await), [(RawTable::Traces, 1)]);
    }

    #[tokio::test]
    async fn a_report_goes_without_clickhouses_memory_when_clickhouse_is_down() {
        let closed = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let down = closed.local_addr().expect("bound");
        drop(closed);
        assert_eq!(read_clickhouse_memory(&clickhouse_at(down)).await, None);
    }

    #[tokio::test(start_paused = true)]
    async fn a_report_goes_without_clickhouses_memory_when_clickhouse_never_answers() {
        // The listener takes the connection and never reads the query.
        let silent = TcpListener::bind("127.0.0.1:0").await.expect("binds");
        let address = silent.local_addr().expect("bound");
        #[expect(
            clippy::disallowed_methods,
            reason = "times the read on the paused clock"
        )]
        let started = tokio::time::Instant::now();
        assert_eq!(read_clickhouse_memory(&clickhouse_at(address)).await, None);
        assert_eq!(started.elapsed(), REPORT_DEADLINE);
    }
}
