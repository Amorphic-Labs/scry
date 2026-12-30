//! Who a request acts for: the one extractor every handler takes its `Principal` from, so logins
//! would replace only this. There are none yet: the loopback bind, with at most a Tailscale Service
//! in front of it, is what keeps others out.

use std::convert::Infallible;
use std::future::{Future, ready};

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use scry_platform::Principal;

use crate::Problem;

/// The principal of a request. Every request is [`Principal::Local`] until logins admit remote
/// callers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Caller(pub(crate) Principal);

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Infallible;

    fn from_request_parts(
        _parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, Infallible>> + Send {
        ready(Ok(Self(Principal::Local)))
    }
}

impl Caller {
    /// Who a change is recorded as made by: `local` for the install's own caller.
    pub(crate) const fn actor(self) -> &'static str {
        match self.0 {
            Principal::Local => "local",
        }
    }

    /// Refuses a caller without the content permission, which reading content and purging it need.
    /// Until logins arrive, every caller is the install's one person, who holds it.
    #[expect(
        clippy::unnecessary_wraps,
        reason = "a remote principal without the permission is refused once logins arrive"
    )]
    pub(crate) const fn require_content_permission(self) -> Result<(), Problem> {
        match self.0 {
            Principal::Local => Ok(()),
        }
    }
}
