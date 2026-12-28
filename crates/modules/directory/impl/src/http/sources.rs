//! The creation sources over REST (ADR-0126 section 6): administrators read them, and switch one
//! on or off with the version and the statement they were shown.

use axum::extract::{Path, State};
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError};
use wrapt_directory_api::DirectoryError;
use wrapt_http::{ApiError, Ctx, IfMatch, Json, Versioned, precondition};
use wrapt_plugin_sdk::directory::{CreatedRecord, LawfulBasis};
use wrapt_privacy_api::RopaActivityState;

use super::DirectoryHttp;
use super::backfills::DirectoryBackfill;
use crate::backfill::Run;
use crate::creation::{Listed, Refusal};

/// What a source creates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorySourceCreates {
    /// People.
    Person,
    /// Organizations.
    Organization,
}

/// The legal basis of keeping what a source collects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorySourceBasis {
    /// A contract with the person.
    Contract,
    /// A legitimate interest.
    LegitimateInterest,
    /// A legal obligation.
    LegalObligation,
    /// The person's consent.
    Consent,
}

/// Whether a source creates records now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum DirectorySourceState {
    /// Switched off.
    Off,
    /// Switched on.
    On,
    /// Switched on, but the statement changed since: nothing is created until an administrator
    /// confirms the new one.
    NeedsConfirmation,
    /// The plugin is not enabled; the switch keeps its position and nothing is created.
    Unavailable,
}

/// A source from which a plugin can create people or organizations, with its switch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryCreationSource {
    /// `<plugin>.<name>`.
    pub(crate) id: String,
    /// The plugin that declares it.
    pub(crate) plugin: String,
    /// The plugin's display name.
    pub(crate) plugin_name: String,
    /// What it creates.
    pub(crate) creates: DirectorySourceCreates,
    /// The name of the switch.
    pub(crate) label: String,
    /// Which records it creates.
    pub(crate) description: String,
    /// The data it starts to keep.
    pub(crate) collects: Vec<String>,
    /// What the data is for.
    pub(crate) purpose: String,
    /// The legal basis.
    pub(crate) lawful_basis: DirectorySourceBasis,
    /// The data class of the records only this source knows.
    pub(crate) data_class: String,
    /// The version of this statement, which switching on confirms.
    pub(crate) statement_version: String,
    /// The position of the switch.
    pub(crate) enabled: bool,
    /// Whether it creates records now.
    pub(crate) state: DirectorySourceState,
    /// The version of the switch, for `If-Match`.
    pub(crate) version: i64,
    /// Who changed the switch last.
    pub(crate) changed_by: Option<Uuid>,
    /// When.
    pub(crate) changed_at: Option<Timestamp>,
    /// Whether the records that existed before can be added too.
    pub(crate) backfill: bool,
    /// The last time they were.
    pub(crate) last_backfill: Option<DirectoryBackfill>,
}

/// Every creation source of the installed plugins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub(crate) struct DirectoryCreationSources {
    /// The sources, by plugin.
    pub(crate) items: Vec<DirectoryCreationSource>,
}

/// The new position of a switch.
#[derive(Debug, Clone, Deserialize, garde::Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DirectoryCreationSourcePatch {
    /// On or off.
    #[garde(skip)]
    pub(crate) enabled: bool,
    /// The `statement_version` the administrator confirmed. Required to switch on.
    #[serde(default)]
    #[garde(inner(length(max = 64)))]
    pub(crate) statement_version: Option<String>,
}

impl DirectoryCreationSource {
    fn new(l: Listed, backfill: bool, last: Option<Run>) -> Self {
        let state = match l.state() {
            RopaActivityState::Off => DirectorySourceState::Off,
            RopaActivityState::On => DirectorySourceState::On,
            RopaActivityState::NeedsConfirmation => DirectorySourceState::NeedsConfirmation,
            RopaActivityState::Unavailable => DirectorySourceState::Unavailable,
        };
        Self {
            statement_version: l.source.statement_version(),
            creates: match l.source.creates {
                CreatedRecord::Person => DirectorySourceCreates::Person,
                CreatedRecord::Organization => DirectorySourceCreates::Organization,
            },
            lawful_basis: match l.source.lawful_basis {
                LawfulBasis::Contract => DirectorySourceBasis::Contract,
                LawfulBasis::LegitimateInterest => DirectorySourceBasis::LegitimateInterest,
                LawfulBasis::LegalObligation => DirectorySourceBasis::LegalObligation,
                LawfulBasis::Consent => DirectorySourceBasis::Consent,
            },
            id: l.source.id,
            plugin: l.plugin,
            plugin_name: l.plugin_name,
            label: l.source.label,
            description: l.source.description,
            collects: l.source.collects,
            purpose: l.source.purpose,
            data_class: l.source.data_class,
            enabled: l.switch.enabled,
            state,
            version: l.switch.version().get(),
            changed_by: l.switch.changed_by,
            changed_at: l.switch.changed_at,
            backfill,
            last_backfill: last.map(Into::into),
        }
    }
}

pub(super) fn refused(refusal: Refusal) -> ApiError {
    match refusal {
        Refusal::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Only administrators can see and change the creation sources."),
        Refusal::NotFound => ApiError::from_code(ErrorCode::NotFound),
        Refusal::NoVersion => ApiError::from_code(ErrorCode::PreconditionRequired)
            .with_detail("Send If-Match with the version of the source you read."),
        Refusal::Stale(current) => ApiError::from_code(ErrorCode::VersionConflict)
            .with_detail("Somebody changed this source meanwhile.")
            .with_extension("current_version", current.get()),
        Refusal::NoStatement => {
            ApiError::from_code(ErrorCode::ValidationFailed).with_errors(vec![FieldError::new(
                "/statement_version",
                "required",
                "Send the version of the statement that was confirmed.",
            )])
        }
        Refusal::Conflict(reason, detail) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(detail)
            .with_extension("reason", reason),
        Refusal::Directory(
            DirectoryError::Fenced | DirectoryError::Unavailable | DirectoryError::Transient(_),
        ) => ApiError::from_code(ErrorCode::ServiceUnavailable),
        Refusal::Directory(error) => {
            tracing::error!(%error, "directory: a creation source request failed");
            ApiError::from_code(ErrorCode::Internal)
        }
    }
}

impl DirectoryHttp {
    /// The sources with their back-fills.
    async fn described(
        &self,
        cx: &Ctx,
        listed: Vec<Listed>,
    ) -> Result<Vec<DirectoryCreationSource>, ApiError> {
        let mut last = self.backfills.latest(cx).await.map_err(refused)?;
        Ok(listed
            .into_iter()
            .map(|l| {
                let (offers, run) = (self.backfills.offers(&l.source), last.remove(&l.source.id));
                DirectoryCreationSource::new(l, offers, run)
            })
            .collect())
    }
}

/// The creation sources of the installed plugins, each with what it creates and collects, why, on
/// what legal basis, and whether it is switched on. Administrators only, in their own session.
#[utoipa::path(get, path = "/directory/sources", operation_id = "directory_sources", tag = "directory",
    responses((status = 200, description = "The sources", body = DirectoryCreationSources)))]
pub(super) async fn get_sources(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
) -> Result<Json<DirectoryCreationSources>, ApiError> {
    let items = s.sources.list(&cx).await.map_err(refused)?;
    s.described(&cx, items)
        .await
        .map(|items| Json(DirectoryCreationSources { items }))
}

/// Switches a creation source on or off. Administrators only, in their own session: never an
/// agent, a service account or an access token. Switching on takes the `statement_version` that
/// was shown; 409 with the `reason` `statement_changed` when it is not the current one, or
/// `plugin_not_enabled`. It affects what arrives from then on. Switching off deletes nothing.
/// `If-Match` with the source's `version` is required (428 without it, 412 when it is stale).
#[utoipa::path(patch, path = "/directory/sources/{id}", operation_id = "directory_source_set", tag = "directory",
    params(
        ("id" = String, Path, description = "The source, `<plugin>.<name>`."),
        ("If-Match" = Option<String>, Header, description = "The version of the source, `\"3\"`."),
    ),
    request_body(content = DirectoryCreationSourcePatch, content_type = "application/merge-patch+json"),
    responses((status = 200, description = "The source", body = DirectoryCreationSource)))]
pub(super) async fn patch_source(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    Json(body): Json<DirectoryCreationSourcePatch>,
) -> Result<Versioned<DirectoryCreationSource>, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let listed = s
        .sources
        .switch(
            &cx,
            &id,
            expected,
            body.enabled,
            body.statement_version.as_deref(),
        )
        .await
        .map_err(refused)?;
    let version = listed.switch.version();
    let source = s
        .described(&cx, vec![listed])
        .await?
        .pop()
        .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))?;
    Ok(Versioned::new(version, source))
}
