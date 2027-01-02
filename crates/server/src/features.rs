//! The feature crates' metrics and migration sets, collected here because each feature crate
//! depends on `scry-query`, which can't call them back.

use std::collections::HashMap;
use std::sync::LazyLock;

use scry_query::{InvalidRegistryError, MetricDef, Registry};
use scry_schema::{MetricId, MigrationSet};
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
    Registry::new(metrics_with_paths().map(|(_, def)| def))
}

/// The web app's path of the sessions view, which lists the sessions and shows each one.
pub(crate) const SESSIONS_PATH: &str = "/sessions";

/// The web app's path of the Usage page, which shows spend and marks harness and model changes.
pub(crate) const USAGE_PATH: &str = "/usage";

/// The web app's path of the Usage page's quota block, which shows every login's windows.
pub(crate) const QUOTA_PATH: &str = "/usage#quota";

/// The web app's path of the Tools page, which shows the error groups.
pub(crate) const TOOLS_PATH: &str = "/tools";

/// The web app's path of the Monitors page, which shows the monitors and their alerts.
pub(crate) const MONITORS_PATH: &str = "/monitors";

/// The web app's path of the page that shows `metric`'s feature, such as `/usage`.
pub(crate) fn metric_app_path(metric: &MetricId) -> Option<&'static str> {
    static PATHS: LazyLock<HashMap<MetricId, &'static str>> = LazyLock::new(|| {
        metrics_with_paths()
            .map(|(path, def)| (def.id, path))
            .collect()
    });
    PATHS.get(metric).copied()
}

/// Every feature's metrics, each with the web app's path of the page that shows its feature.
fn metrics_with_paths() -> impl Iterator<Item = (&'static str, MetricDef)> {
    let on = |path: &'static str| move |def| (path, def);
    scry_feature_usage_cost::metrics()
        .map(on(USAGE_PATH))
        .chain(scry_feature_latency::metrics().map(on("/latency")))
        .chain(scry_feature_quota::metrics().map(on(USAGE_PATH)))
        .chain(scry_feature_tools::metrics().map(on(TOOLS_PATH)))
        .chain(scry_feature_pipeline_health::metrics().map(on("/settings/pipeline")))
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
    fn every_metric_links_to_its_features_path() {
        let registry = registry().expect("valid definitions");
        for def in registry.iter() {
            assert!(metric_app_path(&def.id).is_some(), "{}", def.id);
        }
        let tokens = "scry.tokens".parse().expect("a valid metric id");
        assert_eq!(metric_app_path(&tokens), Some("/usage"));
    }

    #[test]
    fn every_linked_path_is_a_page_of_the_web_app() {
        let route_tree = include_str!("../../../web/apps/app/src/routeTree.gen.ts");
        let (_, pages) = route_tree
            .split_once("export interface FileRoutesByTo {")
            .expect("the route tree lists its pages by link");
        let (pages, _) = pages.split_once('}').expect("the list ends");
        let session = format!("{SESSIONS_PATH}/$sessionId");
        // The features without metrics add no path of their own, so each path the tools link to
        // is named.
        let linked = [
            USAGE_PATH,
            QUOTA_PATH,
            TOOLS_PATH,
            MONITORS_PATH,
            SESSIONS_PATH,
            &session,
        ];
        for path in metrics_with_paths().map(|(path, _)| path).chain(linked) {
            let page = path.split('#').next().expect("a path");
            assert!(pages.contains(&format!("'{page}':")), "{path}");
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
