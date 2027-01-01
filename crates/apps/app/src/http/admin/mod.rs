//! Platform administration routes (PH1).

#[cfg(feature = "bundled-plugins")]
mod analytics_parts;
mod audit;
mod csv;
mod demo;
mod events;
mod jobs;
mod mail;
mod move_checks;
mod move_reconnect;
mod move_servers;
mod move_source;
mod search;
#[cfg(feature = "bundled-plugins")]
mod seed_packs;

use wrapt_http::ApiRouter;

pub use audit::AuditExportLimit;
pub(crate) use move_checks::callback_router as move_callback_router;

pub(crate) fn routes(platform: &crate::Platform) -> ApiRouter {
    let routes = audit::routes(platform.db.clone(), platform.events.clone()).merge(events::routes(
        platform.db.clone(),
        platform.events.clone(),
        platform.plugins.clone(),
    ));
    #[cfg(feature = "bundled-plugins")]
    let routes = routes
        .merge(analytics_parts::routes(platform))
        .merge(seed_packs::routes(platform.clone()));
    routes
        .merge(demo::routes(platform.clone()))
        .merge(jobs::routes(
            platform.db.clone(),
            platform.late_jobs.clone(),
        ))
        .merge(search::routes(
            platform.db.clone(),
            platform.late_jobs.clone(),
            platform.search_providers.clone(),
        ))
        .merge(mail::routes(platform.clone()))
        .merge(move_checks::routes(platform.clone()))
        .merge(move_servers::routes(platform.clone()))
        .merge(move_source::routes(platform.clone()))
        .merge(move_reconnect::routes(platform.clone()))
}

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeMap;
use wrapt_authz::{Resource, Visible, can_see};
use wrapt_core::page::Cursor;
use wrapt_core::principal::DataClass;
use wrapt_core::{ErrorCode, FieldError};
use wrapt_http::{ApiError, Ctx};

/// Whether `principal` may see the content of an event with this snapshot: the same judgment as
/// `wrapt_realtime::can_see_content` (ADR-0006 "admin content gate", ADR-0009). The principal
/// must pass `can_see` at `Content` with the primary class and hold **every** class the snapshot
/// lists (`data_classes`; multi-class entities). An unknown class name fails closed.
fn snapshot_content_visible(
    principal: &wrapt_core::principal::Principal,
    acl: &wrapt_events::AclSnapshot,
    subject_id: uuid::Uuid,
    module: &str,
) -> bool {
    let Ok(classes) = acl.required_classes() else {
        return false;
    };
    let Ok(data_class) = acl
        .data_class
        .as_deref()
        .map(str::parse::<DataClass>)
        .transpose()
    else {
        return false;
    };
    wrapt_authz::holds_classes(principal, classes)
        && can_see(
            principal,
            &Resource {
                id: subject_id,
                module,
                visibility: match acl.visibility {
                    wrapt_events::Visibility::Org => wrapt_authz::Visibility::Org,
                    wrapt_events::Visibility::Restricted => wrapt_authz::Visibility::Restricted,
                },
                acl_principals: &acl.principals,
                data_class,
            },
            Visible::Content,
        )
}

fn error_visible(cx: &Ctx, event: Option<&wrapt_events::admin::ErrorEvent>) -> bool {
    event.is_some_and(|event| {
        snapshot_content_visible(cx.principal(), &event.acl, event.subject_id, &event.module)
    })
}
fn invalid(name: &str) -> ApiError {
    ApiError::from_code(ErrorCode::InvalidQuery).with_errors(vec![FieldError::new(
        format!("/{name}"),
        "invalid_query",
        "invalid parameter",
    )])
}
fn query(raw: Option<&str>, allowed: &[&str]) -> Result<BTreeMap<String, String>, ApiError> {
    let mut result = BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if !allowed.contains(&key.as_ref())
            || result.insert(key.to_string(), value.to_string()).is_some()
        {
            return Err(invalid(&key));
        }
    }
    Ok(result)
}
fn limit(args: &BTreeMap<String, String>, max: u32) -> Result<u32, ApiError> {
    args.get("limit").map_or(Ok(50), |s| {
        s.parse::<u32>()
            .ok()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| invalid("limit"))
    })
}
#[derive(Serialize, Deserialize)]
struct Bound<T> {
    position: T,
    filter: String,
}
fn after<T: DeserializeOwned>(
    cursor: Option<&String>,
    filter: &str,
) -> Result<Option<T>, ApiError> {
    cursor
        .map(|c| {
            let bytes = URL_SAFE_NO_PAD.decode(c).map_err(|_| invalid("cursor"))?;
            let bound: Bound<T> = serde_json::from_slice(&bytes).map_err(|_| invalid("cursor"))?;
            if bound.filter != filter {
                return Err(ApiError::from_code(ErrorCode::CursorMismatch));
            }
            Ok(bound.position)
        })
        .transpose()
}
fn cursor<T: Serialize>(position: T, filter: String) -> Result<Cursor, ApiError> {
    let bytes = serde_json::to_vec(&Bound { position, filter })
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    Ok(Cursor::new(URL_SAFE_NO_PAD.encode(bytes)))
}
fn filter_key(args: &BTreeMap<String, String>) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for (k, v) in args
        .iter()
        .filter(|(k, _)| k.as_str() != "cursor" && k.as_str() != "limit")
    {
        digest.update(k.as_bytes());
        digest.update([0]);
        digest.update(v.as_bytes());
        digest.update([0]);
    }
    format!("{:x}", digest.finalize())
}
async fn audit_change(
    tx: &mut wrapt_db::Tx,
    cx: &Ctx,
    action: &str,
    details: serde_json::Value,
) -> Result<(), ApiError> {
    let mut draft = wrapt_events::AuditDraft::new(
        wrapt_events::AuditCategory::Security,
        action,
        wrapt_events::AuditOutcome::Success,
    )
    .details(details);
    draft.request_id = Some(cx.request_id());
    wrapt_events::audit::record(tx, draft).await?;
    Ok(())
}
