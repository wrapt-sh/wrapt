//! Conversion of platform failures into [`PluginsError`]. The cause is logged, never returned.

use wrapt_db::DbError;
use wrapt_plugins_api::PluginsError;

/// An unexpected failure: logged, answered as `internal`.
pub(crate) fn internal(error: &dyn std::fmt::Display) -> PluginsError {
    tracing::error!(%error, "plugins service failure");
    PluginsError::Internal
}

/// A database failure: unavailable stays unavailable, everything else is `internal`.
pub(crate) fn db(error: &DbError) -> PluginsError {
    match error {
        DbError::Unavailable { .. } => PluginsError::Unavailable,
        other => internal(other),
    }
}

/// A sqlx failure.
pub(crate) fn sqlx_err(error: sqlx::Error) -> PluginsError {
    db(&DbError::from(error))
}

/// A typed refusal of the marketplace flow: its stable code is the `module_code`, its message
/// names rules and ids (the refusal's `Display`).
pub(crate) fn refusal(r: &wrapt_plugin_sdk::refusal::Refusal) -> PluginsError {
    PluginsError::Refused {
        code: r.code(),
        message: r.to_string(),
        details: None,
    }
}

/// A refusal with structured facts for the problem body.
pub(crate) fn refusal_with(
    r: &wrapt_plugin_sdk::refusal::Refusal,
    details: serde_json::Value,
) -> PluginsError {
    PluginsError::Refused {
        code: r.code(),
        message: r.to_string(),
        details: Some(details),
    }
}
