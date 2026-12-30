//! The conversation linking rules: a session's root, each call's requested tier from OTel
//! `response.completed`, and each sampling try's spans to its call.

mod root;
mod span;
mod tier;

use scry_pipeline::Linker;
pub(crate) use span::SpanOf;
pub(crate) use tier::TierOf;

pub(crate) fn linkers() -> Vec<Box<dyn Linker>> {
    vec![
        Box::new(root::RootSession::new()),
        Box::new(TierOf::new()),
        Box::new(SpanOf::new()),
    ]
}
