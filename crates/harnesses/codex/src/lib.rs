//! The Codex harness: capture, normalizers and linkers, each in a module of its own. The
//! normalizers and linkers split into two modules, `conversation` and `tools`.

mod calls;
mod capture;
mod fixture;
mod link;
mod live;
mod normalize;
#[cfg(test)]
mod test_rows;

pub use fixture::{Call, Fixture, TokenUsage};

use std::sync::LazyLock;

use scry_pipeline::{
    Detection, FileContext, Harness, HarnessDef, HostContext, JsonlTail, Linker, NativeIds,
    Normalizer, RawRecord, Roots, Source, TelemetryPlan, async_trait,
};
use scry_schema::AttributeKey;

/// Rollout lines, live and archived.
pub(crate) const ROLLOUT: &str = "codex.rollout";
/// OTLP logs, spans and metrics.
pub(crate) const OTEL: &str = "codex.otel";
/// Hook payloads.
pub(crate) const HOOK: &str = "codex.hook";
/// Quota samples from `account/rateLimits/read`.
pub(crate) const QUOTA: &str = "codex.quota";
/// The attribute a quota poll's record names its login's account in: `auth.json`'s
/// `tokens.account_id`, since `account/rateLimits/read` reports none.
pub(crate) static QUOTA_ACCOUNT: LazyLock<AttributeKey> =
    LazyLock::new(|| "codex.account_id".parse().expect("a valid attribute key"));

/// The Codex harness.
#[derive(Debug, Default)]
pub struct Codex {
    /// Whether scry may ask OpenAI for the login's quota, by starting `codex`. Off, scry has only
    /// the readings the harness records on its own.
    pub can_check_quota: bool,
}

#[async_trait]
impl Harness for Codex {
    fn def(&self) -> &HarnessDef {
        capture::def()
    }

    fn file_context(&self, surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        capture::file_context(surface, line, ctx);
    }

    fn following_line(&self, ctx: &FileContext) -> Option<fn(&mut FileContext, &[u8])> {
        ctx.get(&capture::PREVIOUS_TOTAL)?;
        Some(capture::prefer_record)
    }

    fn file_session(&self, path: &std::path::Path) -> Option<scry_schema::NativeId> {
        capture::thread_of(path.to_str()?)
    }

    fn follow(&self, line: &[u8], fold: &mut scry_pipeline::TurnFold) {
        normalize::conversation::follow(line, fold);
    }

    fn hook_fact(
        &self,
        payload: &[u8],
        hook_id: &scry_schema::HookId,
        at: chrono::DateTime<chrono::Utc>,
    ) -> Option<(scry_schema::NativeId, scry_pipeline::HookFact)> {
        normalize::tools::hook_fact(payload, hook_id, at)
    }

    fn ids(&self, raw: &RawRecord) -> NativeIds {
        capture::ids(raw)
    }

    fn live_readers(&self, roots: &Roots) -> Vec<Box<dyn scry_pipeline::LiveReader>> {
        vec![Box::new(live::Locks(capture::home(roots)))]
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>> {
        capture::sources(roots, self.can_check_quota)
    }

    fn call_streams(&self) -> &'static [scry_pipeline::CallStream] {
        calls::STREAMS
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        let mut normalizers = normalize::conversation::normalizers();
        normalizers.extend(normalize::tools::normalizers());
        normalizers
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        let mut linkers = link::conversation::linkers();
        linkers.extend(link::tools::linkers());
        linkers
    }

    async fn detect(&self, host: &HostContext) -> Detection {
        capture::detect(host).await
    }

    fn telemetry_plan(&self, host: &HostContext, detection: &Detection) -> TelemetryPlan {
        capture::telemetry_plan(host, detection)
    }
}

#[cfg(test)]
mod tests {
    use scry_schema::HarnessKind;
    use scry_schema::test_util::columns_set_for;

    use super::*;

    #[test]
    fn the_def_names_this_harness() {
        assert_eq!(Codex::default().def().kind, HarnessKind::Codex);
    }

    #[test]
    fn the_harness_runs_its_conversation_linkers() {
        let linkers = Codex::default().linkers();
        for id in ["codex.root_session", "codex.tier", "codex.span"] {
            assert!(
                linkers.iter().any(|linker| linker.id().as_str() == id),
                "{id}"
            );
        }
    }

    // Each normalize module adds its fixtures' rows here.
    #[test]
    fn normalizers_leave_the_other_harness_columns_null() {
        let mut rows = normalize::conversation::tests::fixture_rows();
        rows.extend(normalize::tools::tests::fixture_rows());
        assert_eq!(columns_set_for(&HarnessKind::ClaudeCode, &rows), []);
    }
}
