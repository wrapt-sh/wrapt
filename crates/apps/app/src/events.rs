//! The event catalog as the server registers it, for `wrapt-server events` and
//! `cargo xtask events` (KR10b D23).

use wrapt_events::EventTypeInfo;

use crate::BuildError;

/// Every registered event type (platform and modules) with each version's JSON Schema, sorted by
/// type. It composes the app with [`build_with`](crate::build_with) on the document
/// configuration and a lazy pool that never connects, exactly like
/// [`http::static_document`](crate::http::static_document), so it needs no configuration,
/// environment or database and cannot differ from what the server registers.
///
/// # Errors
/// [`BuildError`] when the app cannot be composed (the errors the server would report).
pub async fn static_catalog() -> Result<Vec<EventTypeInfo>, BuildError> {
    Ok(crate::wiring::static_app().await?.platform.events.catalog())
}

/// The catalog as the JSON `wrapt-server events` prints and `cargo xtask events` reads: an
/// array of `{"event_type", "version", "schema"}`, one entry per type and version.
#[must_use]
pub fn to_json(catalog: &[EventTypeInfo]) -> String {
    let entries: Vec<serde_json::Value> = catalog
        .iter()
        .flat_map(|info| {
            info.versions.iter().map(move |v| {
                serde_json::json!({
                    "event_type": info.event_type,
                    "version": v.version,
                    "schema": v.schema,
                })
            })
        })
        .collect();
    // `{:#}` on a `Value` is serde_json's pretty printer.
    format!("{:#}\n", serde_json::Value::Array(entries))
}
