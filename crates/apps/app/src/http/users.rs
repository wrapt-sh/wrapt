//! The people directory's minimal profiles (ID2 D1, D2, D6, D7, D21): search, get and batch
//! lookup over identity's caller-visible service. Query cursors bind the normalised filters.
//! `/users:batchGet` is a literal path, like `/refs:resolve` (see [`super::refs`]).
//! Every agent call writes a content-free audit record, including failed probes.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::rejection::PathRejection;
use axum::extract::{Path, RawQuery, State};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_events::audit::AuditWriter;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_identity::{
    DIRECTORY_BATCH_MAX, DIRECTORY_PAGE_MAX, DIRECTORY_QUERY_MAX, DirectoryKey, DirectoryLookupKey,
    DirectoryQuery, Identity, IdentityError,
};

use super::agent_audit::record_agent_call;
use super::dto::{UserSummary, UserSummaryList, UserSummaryPage};

/// The page size when `limit` is absent.
const DEFAULT_PAGE: u32 = 20;

#[derive(Clone)]
struct UsersHttp {
    identity: Identity,
    audit_writer: Option<Arc<AuditWriter>>,
}

/// The directory routes, over identity and the app's audit writer.
pub(crate) fn routes(identity: Identity, audit_writer: Option<Arc<AuditWriter>>) -> ApiRouter {
    let api = ApiRouter::<UsersHttp>::new()
        .routes(routes!(list))
        .routes(routes!(get))
        .routes(routes!(batch_get));
    ApiRouter::new().nest("/api/v1", api).with_state(UsersHttp {
        identity,
        audit_writer,
    })
}

/// Searches or browses the people visible to the caller, active people by default.
#[utoipa::path(
    get,
    path = "/users",
    operation_id = "users_list",
    tag = "platform",
    params(
        ("q" = Option<String>, Query, description = "Name or handle, trimmed, one leading @ removed and lowercased; at most 64 normalised characters."),
        ("include_inactive" = Option<bool>, Query, description = "Include suspended and deactivated people; true or false, default false."),
        ("cursor" = Option<String>, Query, description = "The previous page's opaque cursor, bound to q and include_inactive."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 50, description = "Page size, from 1 to 50, default 20."),
    ),
    responses(
        (status = 200, description = "A page of minimal profiles", body = UserSummaryPage),
        (status = 400, description = "Invalid query or cursor_mismatch", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn list(
    State(st): State<UsersHttp>,
    cx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<UserSummaryPage>, ApiError> {
    let started = Instant::now();
    let result = async {
        let params = parse_list_query(query.as_deref().unwrap_or_default())?;
        let hash = query_hash(&params);
        let after = params
            .cursor
            .as_deref()
            .map(|cursor| decode_cursor(cursor, &hash))
            .transpose()?;
        let page = st
            .identity
            .directory_search(
                &cx,
                DirectoryQuery {
                    q: params.q.as_deref(),
                    include_inactive: params.include_inactive,
                    after,
                    limit: params.limit,
                },
            )
            .await?;
        Ok(Json(UserSummaryPage {
            items: page.entries.into_iter().map(Into::into).collect(),
            next_cursor: page.next.map(|key| encode_cursor(key, &hash)),
        }))
    }
    .await;
    audited(&st, &cx, "users_list", started, result, |page| {
        page.items.len()
    })
}

/// Looks up a visible person of any status by UUID or by a handle beginning with `@`.
#[utoipa::path(
    get,
    path = "/users/{id}",
    operation_id = "users_get",
    tag = "platform",
    params(("id" = String, Path, description = "A user's UUID or @handle (the @ may be percent-encoded).")),
    responses(
        (status = 200, description = "The minimal profile", body = UserSummary),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Malformed, unknown or invisible user", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn get(
    State(st): State<UsersHttp>,
    cx: Ctx,
    path: Result<Path<String>, PathRejection>,
) -> Result<Json<UserSummary>, ApiError> {
    let started = Instant::now();
    let result = async {
        let Path(raw) = path.map_err(|_| ApiError::from(IdentityError::NotFound))?;
        let key = if raw.starts_with('@') {
            DirectoryLookupKey::Handle(&raw)
        } else {
            DirectoryLookupKey::Id(UserId::from_uuid(
                Uuid::parse_str(&raw).map_err(|_| ApiError::from(IdentityError::NotFound))?,
            ))
        };
        let entry = st
            .identity
            .directory_get(&cx, key)
            .await
            .map_err(|error| match error {
                IdentityError::Invalid(_) => ApiError::from(IdentityError::NotFound),
                other => other.into(),
            })?;
        Ok(Json(entry.into()))
    }
    .await;
    audited(&st, &cx, "users_get", started, result, |_| 1)
}

/// Resolves one to 100 distinct ids and handles, omitting unknown and invisible people.
#[utoipa::path(
    get,
    path = "/users:batchGet",
    operation_id = "users_batch_get",
    tag = "platform",
    params(
        ("ids" = Option<String>, Query, description = "Comma-separated UUIDs, in order of first appearance."),
        ("handles" = Option<String>, Query, description = "Comma-separated case-insensitive handles, with or without @; returned after ids."),
    ),
    responses(
        (status = 200, description = "Visible profiles, once each, ids first then handles", body = UserSummaryList),
        (status = 400, description = "Invalid query, malformed key or outside 1 to 100 distinct keys", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn batch_get(
    State(st): State<UsersHttp>,
    cx: Ctx,
    RawQuery(query): RawQuery,
) -> Result<Json<UserSummaryList>, ApiError> {
    let started = Instant::now();
    let result = async {
        let params = parse_batch_query(query.as_deref().unwrap_or_default())?;
        let keys: Vec<_> = params
            .ids
            .iter()
            .copied()
            .map(DirectoryLookupKey::Id)
            .chain(
                params
                    .handles
                    .iter()
                    .map(|handle| DirectoryLookupKey::Handle(handle)),
            )
            .collect();
        let entries = st.identity.directory_lookup(&cx, &keys).await?;
        Ok(Json(UserSummaryList {
            items: entries.into_iter().map(Into::into).collect(),
        }))
    }
    .await;
    audited(&st, &cx, "users_batch_get", started, result, |list| {
        list.items.len()
    })
}

/// Records success and error exits alike, before returning the original result.
fn audited<T>(
    st: &UsersHttp,
    cx: &Ctx,
    route: &'static str,
    started: Instant,
    result: Result<Json<T>, ApiError>,
    count: impl FnOnce(&T) -> usize,
) -> Result<Json<T>, ApiError> {
    let status = result
        .as_ref()
        .map_or_else(|error| error.problem().status, |_| 200);
    let items = result.as_ref().map_or(0, |Json(body)| count(body));
    record_agent_call(
        st.audit_writer.as_deref(),
        cx,
        route,
        status,
        items,
        started,
    );
    result
}

// ------------------------------------------------------------------------------ queries

struct ListParams {
    q: Option<String>,
    include_inactive: bool,
    cursor: Option<String>,
    limit: u32,
}

fn parse_list_query(query: &str) -> Result<ListParams, ApiError> {
    let mut q = None;
    let mut include_inactive = None;
    let mut cursor = None;
    let mut limit = None;
    for (name, value) in parameters(query)? {
        let repeated = match name.as_str() {
            "q" => q.replace(value).is_some(),
            "include_inactive" => include_inactive.replace(value).is_some(),
            "cursor" => cursor.replace(value).is_some(),
            "limit" => limit.replace(value).is_some(),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        };
        if repeated {
            return Err(invalid_parameter(&name, "given more than once"));
        }
    }
    if normalised_query(q.as_deref()).chars().count() > DIRECTORY_QUERY_MAX {
        return Err(invalid_parameter("q", "at most 64 normalised characters"));
    }
    let include_inactive = match include_inactive.as_deref() {
        None | Some("false") => false,
        Some("true") => true,
        Some(_) => {
            return Err(invalid_parameter(
                "include_inactive",
                "expected true or false",
            ));
        }
    };
    let limit = match limit {
        None => DEFAULT_PAGE,
        Some(raw) => raw
            .parse::<u32>()
            .ok()
            .filter(|n| {
                raw.bytes().all(|b| b.is_ascii_digit()) && (1..=DIRECTORY_PAGE_MAX).contains(n)
            })
            .ok_or_else(|| invalid_parameter("limit", "expected a whole number from 1 to 50"))?,
    };
    Ok(ListParams {
        q,
        include_inactive,
        cursor,
        limit,
    })
}

struct BatchParams {
    ids: Vec<UserId>,
    handles: Vec<String>,
}

fn parse_batch_query(query: &str) -> Result<BatchParams, ApiError> {
    let mut ids = None;
    let mut handles = None;
    for (name, value) in parameters(query)? {
        let repeated = match name.as_str() {
            "ids" => ids.replace(value).is_some(),
            "handles" => handles.replace(value).is_some(),
            other => return Err(invalid_parameter(other, "unknown parameter")),
        };
        if repeated {
            return Err(invalid_parameter(&name, "given more than once"));
        }
    }
    let mut params = BatchParams {
        ids: Vec::new(),
        handles: Vec::new(),
    };
    let mut seen_ids = HashSet::new();
    let mut seen_handles = HashSet::new();
    if let Some(ids) = ids {
        for raw in ids.split(',') {
            let id = Uuid::parse_str(raw.trim())
                .map_err(|_| invalid_parameter("ids", "expected comma-separated UUIDs"))?;
            if seen_ids.insert(id) {
                params.ids.push(UserId::from_uuid(id));
            }
            if params.ids.len() > DIRECTORY_BATCH_MAX {
                return Err(invalid_parameter(
                    "ids",
                    "at most 100 distinct keys in total",
                ));
            }
        }
    }
    if let Some(handles) = handles {
        for raw in handles.split(',') {
            let trimmed = raw.trim();
            let bare = trimmed.strip_prefix('@').unwrap_or(trimmed).to_lowercase();
            // The same grammar as identity's handle check, including legacy final punctuation.
            let mut chars = bare.chars();
            if !chars
                .next()
                .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
                || bare.len() > 39
                || !chars.all(|c| {
                    c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-')
                })
            {
                return Err(invalid_parameter(
                    "handles",
                    "expected comma-separated handles",
                ));
            }
            let handle = format!("@{bare}");
            if seen_handles.insert(handle.clone()) {
                params.handles.push(handle);
            }
            if params.ids.len() + params.handles.len() > DIRECTORY_BATCH_MAX {
                return Err(invalid_parameter(
                    "handles",
                    "at most 100 distinct keys in total",
                ));
            }
        }
    }
    if params.ids.is_empty() && params.handles.is_empty() {
        return Err(invalid_parameter("ids", "give one to 100 ids or handles"));
    }
    Ok(params)
}

/// Form decoding with strict percent escapes and UTF-8, so malformed values cannot silently
/// turn into a different query. Repeated and unknown parameters are checked by each operation.
fn parameters(query: &str) -> Result<Vec<(String, String)>, ApiError> {
    query
        .split('&')
        .filter(|pair| !pair.is_empty())
        .map(|pair| {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = decode_parameter(name, "query")?;
            let value = decode_parameter(value, &name)?;
            Ok((name, value))
        })
        .collect()
}

fn decode_parameter(raw: &str, field: &str) -> Result<String, ApiError> {
    let bad = || invalid_parameter(field, "expected valid percent-encoded UTF-8");
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        match raw.as_bytes()[i] {
            b'+' => bytes.push(b' '),
            b'%' => {
                let hex = raw.get(i + 1..i + 3).ok_or_else(bad)?;
                if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad());
                }
                bytes.push(u8::from_str_radix(hex, 16).map_err(|_| bad())?);
                i += 2;
            }
            byte => bytes.push(byte),
        }
        i += 1;
    }
    // Postgres text cannot contain a NUL, even though it is valid UTF-8.
    if bytes.contains(&0) {
        return Err(bad());
    }
    String::from_utf8(bytes).map_err(|_| bad())
}

fn invalid_parameter(name: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{}", name.replace('~', "~0").replace('/', "~1")),
                "invalid_parameter",
                message,
            )),
    )
}

// ------------------------------------------------------------------------------ cursors

/// Exactly the identity service's normalisation, before its accent-insensitive SQL matching.
fn normalised_query(q: Option<&str>) -> String {
    let trimmed = q.unwrap_or_default().trim();
    trimmed.strip_prefix('@').unwrap_or(trimmed).to_lowercase()
}

/// The first 16 hex characters of SHA-256 over the normalised query and inactive filter.
fn query_hash(params: &ListParams) -> String {
    let bytes = serde_json::to_vec(&(
        normalised_query(params.q.as_deref()),
        params.include_inactive,
    ))
    .unwrap_or_default();
    Sha256::digest(bytes)[..8]
        .iter()
        .fold(String::with_capacity(16), |mut out, byte| {
            out.push(char::from_digit(u32::from(byte >> 4), 16).unwrap_or('0'));
            out.push(char::from_digit(u32::from(byte & 0xf), 16).unwrap_or('0'));
            out
        })
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CursorPayload {
    bucket: u8,
    sort_name: String,
    id: Uuid,
    hash: String,
}

fn encode_cursor(key: DirectoryKey, hash: &str) -> String {
    let bytes = serde_json::to_vec(&CursorPayload {
        bucket: key.bucket,
        sort_name: key.sort_name,
        id: key.id.as_uuid(),
        hash: hash.to_owned(),
    })
    .unwrap_or_default();
    URL_SAFE_NO_PAD.encode(bytes)
}

fn decode_cursor(raw: &str, hash: &str) -> Result<DirectoryKey, ApiError> {
    let bad = || invalid_parameter("cursor", "not a cursor this server issued");
    let bytes = URL_SAFE_NO_PAD.decode(raw).map_err(|_| bad())?;
    let payload: CursorPayload = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    // A JSON `\u0000` decodes to a NUL, which Postgres text rejects (as `decode_parameter` notes).
    if payload.bucket > 3
        || payload.sort_name.contains('\0')
        || payload.hash.len() != 16
        || !payload.hash.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(bad());
    }
    if payload.hash != hash {
        return Err(ApiError::new(
            Problem::new(ErrorCode::CursorMismatch)
                .detail("The cursor was issued for another query; start again without it.")
                .field_error(FieldError::new(
                    "/cursor",
                    "cursor_mismatch",
                    "the query changed",
                )),
        ));
    }
    Ok(DirectoryKey {
        bucket: payload.bucket,
        sort_name: payload.sort_name,
        id: UserId::from_uuid(payload.id),
    })
}
