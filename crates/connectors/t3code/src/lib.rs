//! The T3 Code connector: each thread's title, worktree, branch and settings, and which session
//! delegated it, read from T3 Code's own state, never tokens or content, which the harness's own
//! records hold.

use std::sync::LazyLock;
use std::time::Duration;

use scry_pipeline::{Connector, Linker, Normalizer, RootSpec, Roots, Source};
use scry_schema::ExtId;

mod link;
mod normalize;
mod source;
#[cfg(test)]
mod tests;
mod thread;

/// The connector's owner id.
pub const ID: &str = "t3code";

/// The stream T3 Code's thread records go on.
pub const STATE: &str = "t3code.state";

static CONNECTOR_ID: LazyLock<ExtId> = LazyLock::new(|| ID.parse().expect("a valid id"));

/// T3 Code's home folder: `SCRY_T3CODE_DIR` when set, else `~/.t3`. The variable is scry's own,
/// never T3 Code's `T3CODE_HOME`, which T3 Code exports into every process it starts, so a
/// worktree site started from a T3 Code terminal still reads only its own folder.
static HOME: LazyLock<RootSpec> = LazyLock::new(|| RootSpec {
    env: "SCRY_T3CODE_DIR".into(),
    default: ".t3".into(),
});

/// How often the source looks for new thread events.
const POLL: Duration = Duration::from_secs(5);

/// The state database under T3 Code's home folder (`apps/server/src/config.ts:146-148`).
const STATE_DATABASE: &str = "userdata/statev2.sqlite";

/// The T3 Code connector.
#[derive(Debug, Default)]
pub struct T3Code;

impl Connector for T3Code {
    fn id(&self) -> &ExtId {
        &CONNECTOR_ID
    }

    fn sources(&self, roots: &Roots) -> Vec<Box<dyn Source>> {
        let path = roots.resolve(&CONNECTOR_ID, &HOME).join(STATE_DATABASE);
        vec![Box::new(source::StateSource::new(
            path,
            POLL,
            STATE.parse().expect("a valid stream"),
        ))]
    }

    fn normalizers(&self) -> Vec<Box<dyn Normalizer>> {
        vec![Box::new(normalize::ThreadNormalizer::new())]
    }

    fn linkers(&self) -> Vec<Box<dyn Linker>> {
        vec![Box::new(link::Delegate::new())]
    }
}
