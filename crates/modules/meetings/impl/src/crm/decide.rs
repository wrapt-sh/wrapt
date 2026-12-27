//! "Add to CRM" (MTG-FR-64): the two custom methods that decide a company suggestion of a
//! meeting. Both call the CRM as the caller; the CRM enforces that only the Inbox recipient (the
//! meeting owner) or an admin may decide, and raises or resolves its own Inbox item. Afterwards
//! the meeting is matched again, so the new company appears on it.

use wrapt_core::Ctx;
use wrapt_crm_api::{AddSuggestion, CrmError};
use wrapt_db::Tx;
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{AddToCrm, DismissCrmSuggestion, MeetingDetail};

use crate::SCHEMA;
use crate::access::{facts_for, load_visible, unavailable};
use crate::deps::MeetingsDeps;
use crate::read;

/// Maps the CRM's refusal to the Meetings error the REST layer renders.
fn refused(e: CrmError) -> MeetingsError {
    match e {
        CrmError::Forbidden => MeetingsError::Forbidden,
        CrmError::Invalid(errors) => MeetingsError::Invalid(errors),
        // The CRM hides a suggestion the caller may not decide as missing.
        CrmError::NotFound => MeetingsError::Conflict(
            "The CRM has no open suggestion for this domain that you may decide.".into(),
        ),
        CrmError::Conflict { existing } => MeetingsError::Conflict(match existing {
            Some(company) => format!("The domain already belongs to the company {company}."),
            None => "The domain already belongs to another company.".into(),
        }),
        // `NoOpenDeal` belongs to the signal follow-ups (CC5); the suggestion calls never answer
        // it, so it reads as a changed state.
        CrmError::VersionConflict { .. }
        | CrmError::PreconditionRequired
        | CrmError::NoOpenDeal => {
            MeetingsError::Conflict("The CRM state changed; try again.".into())
        }
        // CC6: the company the suggestion names was merged meanwhile.
        CrmError::AlreadyMerged { survivor } => MeetingsError::Conflict(format!(
            "The company was merged into {survivor}; try again."
        )),
        CrmError::MergeRefused { .. } => {
            MeetingsError::Conflict("The CRM refused the change; try again.".into())
        }
        // A project rule (ADR-0112, PJ6): Meetings names no project yet, so a caller of several
        // projects is asked to try again once Meetings adopts them.
        CrmError::Project(_) => {
            MeetingsError::Conflict("The CRM needs a project for this change.".into())
        }
        CrmError::Disabled | CrmError::Unavailable => MeetingsError::Unavailable,
    }
}

/// The detail of the meeting, the suggestion that names `domain`, or why it cannot be decided.
async fn suggested(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    domain: &str,
) -> Result<MeetingDetail, MeetingsError> {
    let detail = read::get(deps, cx, key).await?;
    // Deciding changes CRM state and the meeting's matches: a write in the meeting's project, so
    // an archived project refuses it before anything happens (the read above already hides a
    // project the caller does not belong to).
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let row = load_visible(&mut tx, cx.principal(), key, false).await;
    tx.rollback().await.map_err(unavailable)?;
    if facts_for(deps, cx.principal(), &row?).await?.archived {
        return Err(MeetingsError::ProjectArchived);
    }
    let domain = domain.trim().to_lowercase();
    if domain.is_empty() {
        return Err(MeetingsError::Invalid(vec![wrapt_core::FieldError::new(
            "/domain",
            "required",
            "Name the suggested domain.",
        )]));
    }
    if !detail.crm_suggestions.iter().any(|s| s.domain == domain) {
        return Err(MeetingsError::Conflict(
            "The meeting has no suggestion for this domain.".into(),
        ));
    }
    Ok(detail)
}

/// Matches the meeting again after the CRM changed.
async fn rematch(deps: &MeetingsDeps, cx: &Ctx, key: &str) -> Result<MeetingDetail, MeetingsError> {
    let detail = read::get(deps, cx, key).await?;
    let system = Ctx::system("meetings.crm_decide", deps.clock.clone());
    let mut tx = Tx::begin(&deps.db, SCHEMA, &system)
        .await
        .map_err(unavailable)?;
    super::rematch(deps, &mut tx, detail.row.id)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(detail)
}

/// Creates the company for a suggested domain as the caller, then matches the meeting again.
///
/// # Errors
/// As [`MeetingsService::add_to_crm`](wrapt_meetings_api::MeetingsService::add_to_crm).
pub(crate) async fn add_to_crm(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    request: AddToCrm,
) -> Result<MeetingDetail, MeetingsError> {
    suggested(deps, cx, key, &request.domain).await?;
    let crm = deps.crm_service().ok_or(MeetingsError::Unavailable)?;
    let name = request
        .name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    crm.add_suggestion(
        cx,
        request.domain.trim(),
        AddSuggestion {
            name,
            create_deal: false,
        },
    )
    .await
    .map_err(refused)?;
    rematch(deps, cx, key).await
}

/// Ignores a suggested domain for good, then matches the meeting again.
///
/// # Errors
/// As [`add_to_crm`].
pub(crate) async fn dismiss(
    deps: &MeetingsDeps,
    cx: &Ctx,
    key: &str,
    request: DismissCrmSuggestion,
) -> Result<MeetingDetail, MeetingsError> {
    suggested(deps, cx, key, &request.domain).await?;
    let crm = deps.crm_service().ok_or(MeetingsError::Unavailable)?;
    crm.ignore_suggestion(cx, request.domain.trim())
        .await
        .map_err(refused)?;
    rematch(deps, cx, key).await
}
