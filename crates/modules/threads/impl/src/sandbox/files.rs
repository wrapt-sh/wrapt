//! `GET /sandbox/{id}/files/{file_id}` (threads-composer TC6): the bytes of a file a message of
//! the thread names, for the guest's threadd.
//!
//! It sits **outside** the control-plane guard of [`super::routes`]: the caller is the thread's
//! own agent token, bound to this sandbox by `x-wrapt-sandbox` (the authenticator checks the
//! binding; this route checks it again against the path). The router is relative to
//! `/api/internal`.
//!
//! * the caller must be an agent principal whose bound sandbox is `{id}` and whose subject is the
//!   thread of that sandbox; anything else (a cookie user, a service account, another thread's
//!   agent) is `403`;
//! * the file must be named by a message of that thread (`threads.message_attachment`), else
//!   `404`; so is a file the files service no longer has;
//! * the answer streams the bytes through `FilesService::content`; nothing is buffered.

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_LENGTH, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use uuid::Uuid;
use wrapt_core::principal::PrincipalKind;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_files_api::FilesError;
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{InternalErrorCode, paths};

use super::{InternalError, locate, system};
use crate::service::Failure;
use crate::{ENABLED, SCHEMA, ThreadsDeps};

/// The route, relative to `/api/internal`. Register it with its own `internal_routes_with`, so the
/// control-plane guard does not cover it.
pub fn file_router(deps: ThreadsDeps) -> Router {
    Router::new().route(paths::FILE, get(file)).with_state(deps)
}

async fn file(
    State(deps): State<ThreadsDeps>,
    auth: wrapt_http::Auth,
    Path((id, file_id)): Path<(String, String)>,
) -> Result<Response, InternalError> {
    let principal = &auth.0.principal;
    if !deps.settings.is_on(&ENABLED, principal) {
        return Err(ThreadsError::Disabled.into());
    }
    let forbidden = || {
        InternalError::new(
            InternalErrorCode::Forbidden,
            "this route is for the thread's own agent token",
        )
    };
    let Some(agent) = principal
        .agent
        .as_ref()
        .filter(|_| principal.kind == PrincipalKind::Agent)
    else {
        return Err(forbidden());
    };
    let key = super::key_of(&id).map_err(|_| forbidden())?;
    if agent.sandbox.as_deref() != Some(id.as_str()) || agent.subject.to_string() != key {
        return Err(forbidden());
    }
    let not_found = || InternalError::from(ThreadsError::NotFound);
    let file_id: Uuid = file_id.parse().map_err(|_| not_found())?;

    let cx = system(&deps);
    let sandbox = id.clone();
    let named = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let sandbox = sandbox.clone();
        Box::pin(async move {
            let (row, _) = locate(tx, &sandbox, false).await?;
            let named: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.message_attachment
                 WHERE file_id = $1 AND thread_id = $2)",
            )
            .bind(file_id)
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(crate::service::unavailable)?;
            Ok::<_, Failure>(named)
        })
    })
    .await
    .map_err(InternalError::from)?;
    if !named {
        return Err(not_found());
    }

    let content = deps
        .files
        .content(&cx, file_id)
        .await
        .map_err(|e| match e {
            FilesError::NotFound => not_found(),
            _ => InternalError::from(ThreadsError::Unavailable),
        })?;
    let mut response = Response::new(Body::from_stream(content.body));
    *response.status_mut() = StatusCode::OK;
    let headers = response.headers_mut();
    if let Ok(value) = HeaderValue::from_str(&content.meta.content_type) {
        headers.insert(CONTENT_TYPE, value);
    }
    headers.insert(CONTENT_LENGTH, HeaderValue::from(content.meta.size_bytes));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    Ok(response.into_response())
}
