//! The Claude Code harness: capture, normalizers and linkers, each in a module of its own. The
//! normalizers and linkers split into two modules, `conversation` and `tools`.

mod calls;
mod capture;
mod link;
mod live;
mod normalize;
mod request_hash;
pub mod status_line;

#[cfg(any(test, feature = "test-util"))]
pub use capture::fixture;
#[cfg(any(test, feature = "test-util"))]
pub use request_hash::{DigestTally, check_transcript, request_digest};

use scry_pipeline::{
    Detection, FileContext, Harness, HarnessDef, HostContext, JsonlTail, Linker, NativeIds,
    Normalizer, RawRecord, Roots, Source, TelemetryPlan, async_trait,
};

/// Transcript lines, main and subagent.
pub(crate) const TRANSCRIPT: &str = "claude-code.transcript";
/// OTLP logs, spans and metrics.
pub(crate) const OTEL: &str = "claude-code.otel";
/// Hook payloads, and the quota Claude Code hands its status line command.
pub(crate) const HOOK: &str = "claude-code.hook";
/// Quota samples from `~/.claude.json` and the usage request.
pub(crate) const QUOTA: &str = "claude-code.quota";

/// The Claude Code harness.
#[derive(Debug, Default)]
pub struct ClaudeCode {
    /// Whether scry may ask Anthropic for the login's quota, by starting `claude`. Off, scry has only
    /// the readings the harness records on its own.
    pub can_check_quota: bool,
}

#[async_trait]
impl Harness for ClaudeCode {
    fn def(&self) -> &HarnessDef {
        capture::def()
    }

    fn file_context(&self, surface: &JsonlTail, line: &[u8], ctx: &mut FileContext) {
        capture::file_context(surface, line, ctx);
    }

    fn file_session(&self, path: &std::path::Path) -> Option<scry_schema::NativeId> {
        capture::sessions_of(path).0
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
        let config = roots.resolve(&(&self.def().kind).into(), &capture::config_dir());
        vec![Box::new(live::Sessions(config))]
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
        assert_eq!(ClaudeCode::default().def().kind, HarnessKind::ClaudeCode);
    }

    // Each normalize module adds its fixtures' rows here.
    #[test]
    fn normalizers_leave_the_other_harness_columns_null() {
        let mut rows = normalize::conversation::tests::fixture_rows();
        rows.extend(normalize::tools::tests::fixture_rows());
        assert_eq!(columns_set_for(&HarnessKind::Codex, &rows), []);
    }
}
