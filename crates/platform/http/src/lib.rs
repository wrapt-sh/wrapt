//! Wrapt HTTP conventions (ADR-0004): the one crate that makes the API conventions the easy
//! path for every module.
//!
//! This crate holds the foundation: problems, the request context, the standard layer stack,
//! authentication and CSRF, JSON and query extractors, and preconditions. Layer 7 of the
//! platform (ADR-0002): it uses `wrapt-core` and `wrapt-db` and is used by the composition
//! root, never by a module.
//!
//! * [`ApiError`] turns any [`wrapt_core::HasErrorCode`] error into an RFC 9457
//!   `application/problem+json` response with a stable `code`; [`problems`] serves the pages the
//!   problem `type` URIs point to.
//! * [`layers::apply`] wraps a router in the standard stack and returns an [`HttpApp`].
//! * [`Ctx`], [`Auth`] and [`AgentContext`] are the extractors handlers use; [`Json`],
//!   [`QueryBody`] and [`ListQuery`] read bodies and query strings; [`IfMatch`],
//!   [`IfNoneMatch`] and [`Versioned`] implement ETag preconditions.

#![warn(missing_docs)]

mod api_router;
mod auth;
mod classify;
mod config;
mod context;
mod error;
pub mod idempotency;
mod json;
pub mod layers;
pub mod onboarding_gate;
pub mod openapi;
pub mod path;
mod precondition;
pub mod problems;
mod project;
mod proxied;
pub mod query;
pub mod ratelimit;
mod rewrite;
mod router;
mod static_site;
#[cfg(feature = "testing")]
pub mod testing;

pub use api_router::{ApiParts, ApiRouter, RouterError};
pub use auth::{AgentContext, Auth, Authentication, Ctx};
pub use classify::is_read_class;
pub use config::{
    DEFAULT_BODY_LIMIT_BYTES, DEFAULT_COMPRESSION_MIN_BYTES, DEFAULT_HANDLER_TIMEOUT_MS, HttpConfig,
};
pub use context::{HttpContext, RequestInfo};
pub use error::{ApiError, ResponseResources, is_unrendered, log_safe_message};
pub use idempotency::IdempotencyKey;
pub use json::{Json, ListQuery, QueryBody, merge_patch};
pub use layers::{HttpApp, install_panic_hook};
pub use precondition::{EntityTag, IfMatch, IfNoneMatch, Precondition, Versioned, precondition};
pub use project::ProjectParam;
pub use proxied::{OffPath, PROXY_KEY_HEADER, ProxiedPaths};
pub use router::{ActionRoute, OperationPath, RouteTable, UNMATCHED_OPERATION};
pub use static_site::{
    DEFAULT_FRAME_SOURCE_TTL, FrameSourceProvider, PluginFolders, SECURITY_HEADERS_FILE,
    StaticSite, StaticSiteError,
};

/// The schema this crate owns (`api`; role `harness_api`).
pub const SCHEMA: wrapt_db::Schema = wrapt_db::Schema::new("api");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> wrapt_db::migrate::MigratorSpec {
    wrapt_db::migrate::MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

#[cfg(test)]
mod tests {
    #[test]
    fn is_read_class_is_available_from_the_crate_root() {
        assert!(crate::is_read_class(
            &axum::http::Method::POST,
            "/api/v1/widgets:query"
        ));
        assert!(!crate::is_read_class(
            &axum::http::Method::PATCH,
            "/api/v1/widgets/{key}"
        ));
    }
}
