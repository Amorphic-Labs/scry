//! Traits a multi-tenant deployment implements, with the single-tenant defaults scry uses.

use std::error::Error;

use async_trait::async_trait;
use scry_schema::TenantId;
use thiserror::Error;

/// Who is asking. Every caller is `Local` until the server authenticates remote ones.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Principal {
    /// A caller on this install: the local agent, or the server on loopback.
    Local,
}

impl Principal {
    /// The principal as an audit record names it, such as `local`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Local => "local",
        }
    }
}

/// Which tenant a caller's data belongs to. The only source of `tenant_id`.
#[async_trait]
pub trait TenantResolver: Send + Sync {
    /// The tenant of `principal`.
    async fn resolve(&self, principal: Principal) -> Result<TenantId, ResolveTenantError>;
}

/// The tenant couldn't be resolved.
#[derive(Debug, Error)]
#[error("cannot resolve the tenant")]
pub struct ResolveTenantError {
    #[source]
    source: Box<dyn Error + Send + Sync>,
}

impl ResolveTenantError {
    /// Wraps the cause.
    pub fn new(source: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self {
            source: source.into(),
        }
    }
}

/// The self-hosted resolver: every caller belongs to the install's one tenant.
#[derive(Clone, Copy, Debug)]
pub struct SingleTenant {
    tenant: TenantId,
}

impl SingleTenant {
    /// Resolves every caller to `tenant`, the install's row in Postgres `tenants`.
    pub const fn new(tenant: TenantId) -> Self {
        Self { tenant }
    }
}

#[async_trait]
impl TenantResolver for SingleTenant {
    async fn resolve(&self, principal: Principal) -> Result<TenantId, ResolveTenantError> {
        match principal {
            Principal::Local => Ok(self.tenant),
        }
    }
}
