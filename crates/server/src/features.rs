//! The feature crates' metrics and migration sets, collected here because each feature crate
//! depends on `scry-query`, which can't call them back.

use scry_query::{InvalidRegistryError, MetricDef, Registry};
use scry_schema::MigrationSet;
use scry_store::core_migrations;

/// Every ClickHouse migration set, in the order the runner applies them: core's first, then each
/// feature's after the sets whose views and tables its views read.
pub fn migration_sets() -> Vec<MigrationSet> {
    vec![
        core_migrations(),
        scry_feature_usage_cost::migrations(),
        scry_feature_latency::migrations(),
    ]
}

/// The metric registry: every feature's metrics, refusing two definitions with one id and a
/// definition that breaks a rule.
pub(crate) fn registry() -> Result<Registry, InvalidRegistryError> {
    Registry::new(metrics())
}

/// The web app's path of the sessions view, which lists the sessions and shows each one.
pub(crate) const SESSIONS_PATH: &str = "/sessions";

/// The web app's path of the Monitors page, which shows the monitors and their alerts.
pub(crate) const MONITORS_PATH: &str = "/monitors";

/// The web app's path of the Usage page, which shows spend and marks harness and model changes.
pub(crate) const USAGE_PATH: &str = "/usage";

/// The web app's path of the Tools page, which shows the error groups.
pub(crate) const TOOLS_PATH: &str = "/tools";

/// Every feature's metrics.
fn metrics() -> impl Iterator<Item = MetricDef> {
    scry_feature_usage_cost::metrics()
        .chain(scry_feature_latency::metrics())
        .chain(scry_feature_quota::metrics())
        .chain(scry_feature_tools::metrics())
        .chain(scry_feature_pipeline_health::metrics())
}

#[cfg(test)]
mod tests {
    use chrono::{TimeDelta, TimeZone as _, Utc};
    use scry_query::{MetricQuery, Page, QueryShape, TimeRange};
    use scry_store::test_util::TestStores;

    use super::*;

    #[test]
    fn the_registry_holds_scry_tokens_and_every_definition_keeps_the_rules() {
        let registry = registry().expect("valid definitions");
        let tokens = "scry.tokens".parse().expect("a valid metric id");
        assert!(registry.get(&tokens).is_some());
    }

    #[test]
    fn every_linked_path_is_a_page_of_the_web_app() {
        let route_tree = include_str!("../../../web/apps/app/src/routeTree.gen.ts");
        let (_, pages) = route_tree
            .split_once("export interface FileRoutesByTo {")
            .expect("the route tree lists its pages by link");
        let (pages, _) = pages.split_once('}').expect("the list ends");
        let session = format!("{SESSIONS_PATH}/$sessionId");
        for path in [
            USAGE_PATH,
            TOOLS_PATH,
            MONITORS_PATH,
            SESSIONS_PATH,
            &session,
        ] {
            assert!(pages.contains(&format!("'{path}':")), "{path}");
        }
    }

    #[tokio::test]
    #[ignore = "needs the services"]
    async fn every_registered_metric_runs_with_the_columns_the_store_reads() {
        // Records missing a column the compiled query reads fail to run.
        let clickhouse = TestStores::migrated_for(&migration_sets()).await.clickhouse;
        let start = Utc
            .with_ymd_and_hms(2026, 1, 1, 0, 0, 0)
            .single()
            .expect("a valid time");
        let query = MetricQuery {
            range: TimeRange::new(start, start + TimeDelta::days(1)).expect("a valid range"),
            shape: QueryShape::Totals,
            filters: Box::new([]),
            group_by: None,
            page: Page::default(),
        };
        for def in registry().expect("valid definitions").iter() {
            if matches!(def.source, scry_query::MetricSource::Counted(_)) {
                def.series_limit(&query).expect("valid request");
                assert_eq!(
                    def.compile(&query).unwrap_err(),
                    scry_query::CompileError::NoSql
                );
                continue;
            }
            let compiled = def.compile(&query).expect("no filters");
            if let Err(err) = clickhouse.fetch(&compiled.query).await {
                panic!("metric {} doesn't run: {err:?}", def.id);
            }
        }
    }
}
