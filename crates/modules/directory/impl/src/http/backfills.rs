//! Adding the earlier records of a creation source over REST (ADR-0126 section 6): a preview with
//! its token, the start, and how far it is. Administrators only, in their own session.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_http::{ApiError, Ctx, Json};

use super::DirectoryHttp;
use super::sources::refused;
use crate::backfill::Run;

/// What adding the earlier records of a source would do now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryBackfillPreview {
    /// Starts exactly this back-fill, once, for the administrator who asked.
    pub(crate) preview_token: Uuid,
    /// Until when the token works: 15 minutes.
    pub(crate) expires_at: Timestamp,
    /// How many people or organizations would be created.
    pub(crate) eligible: i64,
    /// How many are skipped because the person was erased.
    pub(crate) erased: i64,
    /// How many are known already.
    pub(crate) known: i64,
    /// How many have an address or a domain that is never added: free mail for an organization,
    /// disposable, internal and ignored domains.
    pub(crate) excluded: i64,
    /// How many are older than the plugin keeps its data.
    pub(crate) outside_retention: i64,
}

/// What became of a back-fill.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectoryBackfillState {
    /// It goes on in the background.
    Running,
    /// Every earlier record was looked at.
    Finished,
    /// The source or its plugin was switched off meanwhile. What was added stays.
    Stopped,
    /// It could not go on; a new preview adds what is missing.
    Failed,
}

/// A back-fill that was started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryBackfill {
    /// Its id, the token it was started with.
    pub(crate) id: Uuid,
    /// The source.
    pub(crate) source: String,
    /// Where it is.
    pub(crate) state: DirectoryBackfillState,
    /// Who started it.
    pub(crate) requested_by: Uuid,
    /// When.
    pub(crate) started_at: Option<Timestamp>,
    /// When it ended.
    pub(crate) finished_at: Option<Timestamp>,
    /// How many records the preview counted.
    pub(crate) total: i64,
    /// How many were looked at so far.
    pub(crate) done: i64,
    /// How many people or organizations were created.
    pub(crate) created: i64,
    /// How many were skipped because the person was erased.
    pub(crate) erased: i64,
    /// How many were known already.
    pub(crate) known: i64,
    /// How many had an address or a domain that is never added, are gone since the preview, or
    /// could not be added.
    pub(crate) excluded: i64,
}

impl From<Run> for DirectoryBackfill {
    fn from(r: Run) -> Self {
        Self {
            id: r.id,
            source: r.source,
            state: match r.state.as_str() {
                "running" => DirectoryBackfillState::Running,
                "finished" => DirectoryBackfillState::Finished,
                "stopped" => DirectoryBackfillState::Stopped,
                _ => DirectoryBackfillState::Failed,
            },
            requested_by: r.requested_by,
            started_at: r.started_at,
            finished_at: r.finished_at,
            total: r.total,
            done: r.counts.all(),
            created: r.counts.created,
            erased: r.counts.erased,
            known: r.counts.known,
            excluded: r.counts.excluded,
        }
    }
}

/// The preview to start.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryBackfillStart {
    /// The `preview_token` of the preview the administrator saw.
    #[garde(skip)]
    pub(crate) preview_token: Uuid,
}

/// Counts what adding the earlier records of a source would do: how many would be created, and
/// how many are skipped and why. Nothing is created. Administrators only, in their own session.
/// 409 with the `reason` `source_off`, `plugin_not_enabled` or `backfill_unsupported`.
#[utoipa::path(post, path = "/directory/sources/{id}:previewBackfill", operation_id = "directory_source_preview_backfill", tag = "directory",
    params(("id" = String, Path, description = "The source, `<plugin>.<name>`.")),
    responses((status = 200, description = "The numbers and the token that starts it", body = DirectoryBackfillPreview)))]
pub(super) async fn post_preview(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<DirectoryBackfillPreview>, ApiError> {
    let preview = s.backfills.preview(&cx, &id).await.map_err(refused)?;
    Ok(Json(DirectoryBackfillPreview {
        preview_token: preview.token,
        expires_at: preview.expires_at,
        eligible: preview.counts.created,
        erased: preview.counts.erased,
        known: preview.counts.known,
        excluded: preview.counts.excluded,
        outside_retention: preview.outside_retention,
    }))
}

/// Starts adding the earlier records of a source, in the background. Takes the token of a preview
/// the same administrator asked for in the last 15 minutes. 409 with the `reason`
/// `preview_expired`, `backfill_running`, `source_off` or `plugin_not_enabled`.
#[utoipa::path(post, path = "/directory/sources/{id}:backfill", operation_id = "directory_source_backfill", tag = "directory",
    params(("id" = String, Path, description = "The source, `<plugin>.<name>`.")),
    request_body = DirectoryBackfillStart,
    responses((status = 202, description = "The back-fill that was started", body = DirectoryBackfill)))]
pub(super) async fn post_backfill(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<DirectoryBackfillStart>,
) -> Result<(StatusCode, Json<DirectoryBackfill>), ApiError> {
    let run = s
        .backfills
        .start(&cx, &id, body.preview_token)
        .await
        .map_err(refused)?;
    Ok((StatusCode::ACCEPTED, Json(run.into())))
}

/// How far a back-fill is. Administrators only, in their own session.
#[utoipa::path(get, path = "/directory/backfills/{id}", operation_id = "directory_backfill", tag = "directory",
    params(("id" = Uuid, Path, description = "The back-fill's id.")),
    responses((status = 200, description = "The back-fill", body = DirectoryBackfill)))]
pub(super) async fn get_backfill(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<DirectoryBackfill>, ApiError> {
    s.backfills
        .read(&cx, id)
        .await
        .map(|run| Json(run.into()))
        .map_err(refused)
}
