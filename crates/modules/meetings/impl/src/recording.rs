//! What `meetings.set_recording` does (CC3 plan D15, ADR-0047): under ADR-0047 there is no bot, so
//! "record" means import under the rules. The three actions are the existing controls and nothing
//! looser than the REST routes allow: `skip` is the meeting's "don't import", `private` the
//! owner's move to a private meeting, `import` takes a skip back or returns a private meeting to
//! standard. On a series the same three words set its `import_mode` (D8), where an attendee may
//! only make the import stricter.
//!
//! The person's own token applies it directly through [`perform`]; an agent's request reaches it
//! only after a person approved the proposal (`apply`).

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_meetings_api::dto::{PatchMeeting, PatchSeries, SkipRequest};
use wrapt_meetings_api::{
    CaptureStatus, MeetingVisibility, MeetingsError, RecordDecision, SeriesImportMode, SkipReason,
};

use crate::SCHEMA;
use crate::access::is_agent;
use crate::deps::MeetingsDeps;
use crate::settings::ensure_enabled;
use crate::{purge, read, series, write};

/// What the caller asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Act {
    /// Import under the rules (a skip is taken back, a private meeting becomes standard).
    Import,
    /// Import as a private meeting.
    Private,
    /// Do not import.
    Skip,
}

impl Act {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Private => "private",
            Self::Skip => "skip",
        }
    }

    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "import" => Some(Self::Import),
            "private" => Some(Self::Private),
            "skip" => Some(Self::Skip),
            _ => None,
        }
    }

    const fn series_mode(self) -> SeriesImportMode {
        match self {
            Self::Import => SeriesImportMode::Default,
            Self::Private => SeriesImportMode::Private,
            Self::Skip => SeriesImportMode::Skip,
        }
    }

    const fn of_mode(mode: SeriesImportMode) -> Self {
        match mode {
            SeriesImportMode::Default => Self::Import,
            SeriesImportMode::Private => Self::Private,
            SeriesImportMode::Skip => Self::Skip,
        }
    }
}

/// What the request is about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Subject {
    /// A meeting, by key (`M-41`).
    Meeting(String),
    /// A recurring series.
    Series(Uuid),
}

impl Subject {
    /// A meeting key or a series id.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if let Ok(id) = Uuid::parse_str(text) {
            return Some(Self::Series(id));
        }
        let digits = text
            .strip_prefix("M-")
            .or_else(|| text.strip_prefix("m-"))?;
        crate::access::number_of(&format!("M-{digits}"))?;
        Some(Self::Meeting(format!("M-{digits}")))
    }
}

/// Where the subject stands now, as the caller sees it.
#[derive(Debug, Clone)]
pub(crate) struct State {
    /// The current setting.
    pub now: Act,
    /// The version of the meeting or series.
    pub version: Version,
    /// Whether the meeting holds imported content (a skip purges it for good).
    pub content: bool,
    /// Whether the meeting is private (its proposals carry the private class).
    pub private: bool,
    /// An occurrence the caller can see, for a series (where a proposal is filed).
    pub occurrence: Option<String>,
    can_skip: bool,
    owner: bool,
    can_edit: bool,
    can_restrict: bool,
}

/// What `perform` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Done {
    /// The setting before.
    pub before: Act,
    /// The setting after.
    pub after: Act,
    /// Whether a skip purged imported content (it cannot come back).
    pub purged: bool,
    /// The version after.
    pub version: Version,
}

/// Reads the subject as the caller sees it. `NotFound` when the caller cannot see it.
pub(crate) async fn state_of(
    deps: &MeetingsDeps,
    cx: &Ctx,
    subject: &Subject,
) -> Result<State, MeetingsError> {
    ensure_enabled(&deps.settings, cx.principal())?;
    match subject {
        Subject::Meeting(key) => {
            // The owner of a private meeting who does not hold its class still reads its
            // metadata (they may take it back to standard).
            let detail = match read::get(deps, cx, key).await {
                Err(MeetingsError::NotFound) => read::metadata_only(deps, cx, key).await?,
                other => other?,
            };
            let owner = !is_agent(cx.principal())
                && detail.owner.as_ref().and_then(|o| o.user_id) == Some(cx.principal().user_id);
            let now = if detail.row.import.decision == RecordDecision::Skip {
                Act::Skip
            } else if detail.row.private {
                Act::Private
            } else {
                Act::Import
            };
            let content = detail.summary.is_some()
                || detail
                    .captures
                    .iter()
                    .any(|c| c.status == CaptureStatus::Imported);
            Ok(State {
                now,
                version: detail.row.version,
                content,
                private: detail.row.private,
                occurrence: None,
                can_skip: detail.capabilities.skip || owner,
                owner,
                can_edit: false,
                can_restrict: false,
            })
        }
        Subject::Series(id) => {
            let detail = series::settings::get(deps, cx, *id).await?;
            Ok(State {
                now: Act::of_mode(detail.row.settings.import_mode),
                version: detail.row.version,
                content: false,
                private: false,
                occurrence: detail.meetings.first().map(|m| m.key.clone()),
                can_skip: false,
                owner: false,
                can_edit: detail.row.can_edit,
                can_restrict: detail.row.can_restrict,
            })
        }
    }
}

/// Whether the caller may do `act` (the same permissions as REST, only stricter for meetings the
/// caller does not own). The service enforces them again when the change is made.
pub(crate) fn check(state: &State, subject: &Subject, act: Act) -> Result<(), MeetingsError> {
    let allowed = match subject {
        Subject::Meeting(_) => match act {
            Act::Skip => state.can_skip,
            Act::Private => state.owner,
            // Taking a skip back is the skipper's or the owner's; a private meeting returns to
            // standard by its owner only.
            Act::Import => {
                if state.now == Act::Skip {
                    state.can_skip
                } else {
                    state.owner
                }
            }
        },
        Subject::Series(_) => match act {
            Act::Import => state.can_edit,
            Act::Private | Act::Skip => state.can_restrict,
        },
    };
    if allowed || state.now == act {
        Ok(())
    } else {
        Err(MeetingsError::Forbidden)
    }
}

/// What follows the commit of a change: Files is asked to remove the videos of a skip, Tasks is
/// told of its purge, playback grants of a changed audience end, derived tasks of a private
/// meeting are narrowed. Each is persisted in the change's transaction and finished by a sweep or
/// a job, so this is the fast path and its failure leaves nothing undone.
#[derive(Default)]
pub(crate) struct Later {
    meeting: Option<Uuid>,
    skipped: Option<purge::Skipped>,
    patched: Option<write::Patched>,
}

impl Later {
    /// Runs the work that follows the commit.
    ///
    /// # Errors
    /// `Unavailable` when the narrowing of derived tasks fails (the persisted obligation stays).
    pub(crate) async fn run(self, deps: &MeetingsDeps) -> Result<(), MeetingsError> {
        if let Some(skipped) = self.skipped {
            skipped.after_commit(deps).await;
        }
        if let (Some(patched), Some(id)) = (self.patched, self.meeting) {
            patched.after_commit(deps, id, patched.changed).await?;
        }
        Ok(())
    }
}

/// Makes the change as `cx`, who must be a person, in its own transaction. Repeating a request
/// that already holds is a no-op.
///
/// # Errors
/// `NotFound`, `Forbidden`, `LegalHold` and `Conflict` as the REST routes answer, `Disabled`.
pub(crate) async fn perform(
    deps: &MeetingsDeps,
    cx: &Ctx,
    subject: &Subject,
    act: Act,
) -> Result<Done, MeetingsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|_| MeetingsError::Unavailable)?;
    let (done, later) = perform_in(deps, cx, &mut tx, subject, act).await?;
    tx.commit().await.map_err(|_| MeetingsError::Unavailable)?;
    later.run(deps).await?;
    Ok(done)
}

/// [`perform`] in the caller's transaction, so that the change commits together with whatever
/// else the caller records in it (the apply handler's ledger row, ADR-0090). The caller runs the
/// returned [`Later`] after the commit.
///
/// # Errors
/// As [`perform`].
pub(crate) async fn perform_in(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    subject: &Subject,
    act: Act,
) -> Result<(Done, Later), MeetingsError> {
    let before = state_of(deps, cx, subject).await?;
    check(&before, subject, act)?;
    if before.now == act {
        let done = Done {
            before: act,
            after: act,
            purged: false,
            version: before.version,
        };
        return Ok((done, Later::default()));
    }
    match subject {
        Subject::Series(id) => {
            let patch = PatchSeries {
                import_mode: Some(act.series_mode()),
                ..PatchSeries::default()
            };
            let version =
                series::settings::update_in(deps, cx, tx, *id, patch, Some(before.version)).await?;
            let done = Done {
                before: before.now,
                after: act,
                purged: false,
                version,
            };
            Ok((done, Later::default()))
        }
        Subject::Meeting(key) => {
            let row = write::lock_in(deps, tx, cx, key, None, write::Need::Edit).await?;
            let id = row.id;
            let mut later = Later {
                meeting: Some(id),
                ..Later::default()
            };
            match act {
                Act::Skip => {
                    let request = SkipRequest {
                        reason: SkipReason::ManualSkip,
                        objector_participant_id: None,
                    };
                    later.skipped = purge::skip_in(deps, cx, tx, &row, request).await?;
                }
                Act::Private => {
                    if before.now == Act::Skip {
                        return Err(MeetingsError::Conflict(
                            "The meeting was skipped; take the skip back first.".into(),
                        ));
                    }
                    later.patched =
                        Some(visibility(deps, cx, tx, &row, MeetingVisibility::Private).await?);
                }
                Act::Import => {
                    if before.now == Act::Skip {
                        purge::unskip_in(deps, cx, tx, &row).await?;
                    } else {
                        later.patched = Some(
                            visibility(deps, cx, tx, &row, MeetingVisibility::Standard).await?,
                        );
                    }
                }
            }
            let version: i64 =
                sqlx::query_scalar("SELECT version FROM meetings.meeting WHERE id = $1")
                    .bind(id)
                    .fetch_one(&mut **tx)
                    .await
                    .map_err(|_| MeetingsError::Unavailable)?;
            let done = Done {
                before: before.now,
                after: act,
                purged: act == Act::Skip && before.content,
                version: Version::try_from(version).map_err(|_| MeetingsError::Unavailable)?,
            };
            Ok((done, later))
        }
    }
}

async fn visibility(
    deps: &MeetingsDeps,
    cx: &Ctx,
    tx: &mut Tx,
    row: &crate::meeting::MeetingRow,
    target: MeetingVisibility,
) -> Result<write::Patched, MeetingsError> {
    let patch = PatchMeeting {
        title: None,
        category: None,
        visibility: Some(target),
    };
    write::patch_in(deps, cx, tx, row, None, &patch).await
}
