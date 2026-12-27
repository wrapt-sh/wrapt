//! Meetings' C8 handlers (CC3 plan D15, ADR-0090): `meetings.set_recording` and
//! `meetings.add_draft`. Both keep one ledger row per `(proposal, operation)` with a fence and the
//! recorded result, authorize with the deciding person's context, and return a recorded result
//! before looking at either authorization or the fence.
//!
//! Review B2: ADR-0009 forbids agents to change visibility, and `set_recording` skips, imports or
//! makes private. A proposal an agent made is therefore applied only after a person approved it.
//! The shell records that approval as the proposal's `validated` values (written by the approval
//! and by nothing else), so a handler call for an agent's proposal without them is refused in
//! `validate` (when the agent itself asks for an approved proposal) and in `apply`.

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_core::actor::ActorKind;
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_db::Tx;
use wrapt_meetings_api::MeetingsError;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffRow, DiffValueType,
    Operation, PolicyFloor, ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall,
    Reverted, SettleError, Settled, Validated,
};

use crate::SCHEMA;
use crate::access::is_agent;
use crate::deps::{LateMeetings, MeetingsDeps};
use crate::recording::{self, Act, Subject};
use crate::settings::ensure_enabled;

/// The kind of a recording proposal.
pub const SET_RECORDING: &str = "meetings.set_recording";
/// The kind of a draft proposal.
pub const ADD_DRAFT: &str = "meetings.add_draft";
/// The kind of a share proposal (PJ4S): share a meeting with another project.
pub const SHARE: &str = "meetings.share";

/// The longest draft title and body (the table's checks).
pub(crate) const TITLE_MAX: usize = 255;
pub(crate) const BODY_MAX: usize = 20_000;

/// The handlers over one late dependency cell.
#[must_use]
pub fn apply_handlers(late: LateMeetings) -> Vec<Arc<dyn ApplyHandler>> {
    vec![
        Arc::new(Handler {
            late: late.clone(),
            kind: Kind::SetRecording,
        }),
        Arc::new(Handler {
            late: late.clone(),
            kind: Kind::AddDraft,
        }),
        Arc::new(Handler {
            late,
            kind: Kind::Share,
        }),
    ]
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    SetRecording,
    AddDraft,
    Share,
}

struct Handler {
    late: LateMeetings,
    kind: Kind,
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn unknown<T>(_: T) -> ApplyError {
    ApplyError::Unknown("the Meetings operation could not be confirmed".into())
}

fn failure(error: &MeetingsError) -> ApplyError {
    match error {
        MeetingsError::NotFound => refused(ErrorCode::NotFound, "the meeting was not found"),
        MeetingsError::Forbidden => refused(
            ErrorCode::Forbidden,
            "not allowed to do this to the meeting",
        ),
        MeetingsError::LegalHold => {
            refused(ErrorCode::Conflict, "the meeting is under a legal hold")
        }
        MeetingsError::Conflict(message) => refused(ErrorCode::Conflict, message),
        MeetingsError::VersionConflict { .. } | MeetingsError::PreconditionRequired => {
            ApplyError::Stale { current: json!({}) }
        }
        MeetingsError::Invalid(_) => refused(ErrorCode::ValidationFailed, "the change is invalid"),
        MeetingsError::ProjectRequired => {
            refused(ErrorCode::ProjectRequired, "the change needs a project")
        }
        MeetingsError::ProjectModuleDisabled => refused(
            ErrorCode::ProjectModuleDisabled,
            "Meetings is switched off in the project",
        ),
        MeetingsError::ProjectArchived => {
            refused(ErrorCode::ProjectArchived, "the project is archived")
        }
        MeetingsError::ShareModuleOff => refused(
            ErrorCode::MeetingsShareModuleOff,
            "Meetings is switched off in the target project",
        ),
        MeetingsError::ShareRestricted => refused(
            ErrorCode::MeetingsShareRestricted,
            "a restricted meeting cannot be shared",
        ),
        MeetingsError::ShareHome => refused(
            ErrorCode::MeetingsShareHome,
            "the meeting already belongs to that project",
        ),
        MeetingsError::Disabled | MeetingsError::Unavailable => unknown(()),
    }
}

fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}

/// Whether an agent made the proposal.
fn agent_proposal(view: &ProposalView) -> bool {
    view.proposer.kind() == ActorKind::Agent
}

/// Review B2: an agent's proposal needs the approval a person recorded.
fn require_approval(view: &ProposalView) -> Result<(), ApplyError> {
    if agent_proposal(view) && view.validated.is_none() {
        return Err(refused(
            ErrorCode::Forbidden,
            "an agent's proposal needs a person's approval",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct RecordingPayload {
    action: Act,
    /// The series when the request is about one; the proposal's target is then an occurrence.
    #[serde(default)]
    series: Option<Uuid>,
}

#[derive(Deserialize)]
struct SharePayload {
    /// The project to share with, a slug or an id.
    project: String,
}

#[derive(Deserialize)]
struct DraftPayload {
    title: String,
    body_md: String,
}

fn parse<T: serde::de::DeserializeOwned>(value: &Value) -> Result<T, ApplyError> {
    serde_json::from_value(value.clone()).map_err(|_| {
        refused(
            ErrorCode::ValidationFailed,
            "the Meetings proposal payload is invalid",
        )
    })
}

fn meeting_key(view: &ProposalView) -> Result<String, ApplyError> {
    view.target
        .as_ref()
        .map(|t| t.reference.to_string())
        .ok_or_else(|| {
            refused(
                ErrorCode::ValidationFailed,
                "a Meetings proposal needs a meeting",
            )
        })
}

/// The recording request with a reviewer's edit of the `recording` field applied.
fn recording_request(
    view: &ProposalView,
    edits: Option<&Value>,
) -> Result<(Subject, Act), ApplyError> {
    let payload: RecordingPayload = parse(&view.payload)?;
    let mut act = payload.action;
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits = edits.as_object().ok_or_else(|| {
            refused(
                ErrorCode::ValidationFailed,
                "reviewer edits must be a field patch",
            )
        })?;
        if edits.keys().any(|k| k != "recording") {
            return Err(refused(
                ErrorCode::Forbidden,
                "reviewer edits must name the proposed recording field",
            ));
        }
        if let Some(edit) = edits.get("recording") {
            act = edit.as_str().and_then(Act::parse).ok_or_else(|| {
                refused(
                    ErrorCode::ValidationFailed,
                    "recording must be import, private or skip",
                )
            })?;
        }
    }
    let subject = match payload.series {
        Some(id) => Subject::Series(id),
        None => Subject::Meeting(meeting_key(view)?),
    };
    Ok((subject, act))
}

/// The project of a share proposal, with a reviewer's edit of the `shared_with` field applied.
fn share_request(view: &ProposalView, edits: Option<&Value>) -> Result<String, ApplyError> {
    let mut project = parse::<SharePayload>(&view.payload)?.project;
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits = edits.as_object().ok_or_else(|| {
            refused(
                ErrorCode::ValidationFailed,
                "reviewer edits must be a field patch",
            )
        })?;
        if edits.keys().any(|k| k != "shared_with") {
            return Err(refused(
                ErrorCode::Forbidden,
                "reviewer edits must name the proposed shared_with field",
            ));
        }
        if let Some(edit) = edits.get("shared_with") {
            project = edit
                .as_str()
                .ok_or_else(|| refused(ErrorCode::ValidationFailed, "shared_with must be text"))?
                .to_owned();
        }
    }
    let project = project.trim().to_owned();
    if project.is_empty() || project.chars().count() > 120 {
        return Err(refused(
            ErrorCode::ValidationFailed,
            "the project must have 1 to 120 characters",
        ));
    }
    Ok(project)
}

/// The draft with the reviewer's edits applied.
fn draft_request(
    view: &ProposalView,
    edits: Option<&Value>,
) -> Result<(String, String), ApplyError> {
    let mut draft: DraftPayload = parse(&view.payload)?;
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits = edits.as_object().ok_or_else(|| {
            refused(
                ErrorCode::ValidationFailed,
                "reviewer edits must be a field patch",
            )
        })?;
        if edits.keys().any(|k| k != "title" && k != "body_md") {
            return Err(refused(
                ErrorCode::Forbidden,
                "reviewer edits must name the proposed draft fields",
            ));
        }
        for (field, target) in [("title", &mut draft.title), ("body_md", &mut draft.body_md)] {
            if let Some(edit) = edits.get(field) {
                *target = edit
                    .as_str()
                    .ok_or_else(|| {
                        refused(ErrorCode::ValidationFailed, "a draft field must be text")
                    })?
                    .to_owned();
            }
        }
    }
    let title = draft.title.trim().to_owned();
    if title.is_empty() || title.chars().count() > TITLE_MAX {
        return Err(refused(
            ErrorCode::ValidationFailed,
            "the draft title must have 1 to 255 characters",
        ));
    }
    if draft.body_md.trim().is_empty() || draft.body_md.chars().count() > BODY_MAX {
        return Err(refused(
            ErrorCode::ValidationFailed,
            "the draft must have 1 to 20,000 characters",
        ));
    }
    Ok((title, draft.body_md))
}

/// The fast path after the commit. The work it does is persisted in the transaction and finished
/// by a sweep or a job, so a failure here never undoes or hides the recorded result.
async fn after(deps: &MeetingsDeps, later: recording::Later) {
    if let Err(error) = later.run(deps).await {
        tracing::warn!(%error, "work owed after a recording change waits for its sweep");
    }
}

mod ledger {
    use serde_json::Value;
    use uuid::Uuid;
    use wrapt_db::Tx;

    pub(super) async fn lock(
        tx: &mut Tx,
        id: Uuid,
        op: &str,
    ) -> Result<(i64, Option<Value>), sqlx::Error> {
        sqlx::query(
            "INSERT INTO meetings.apply_ledger (proposal_id, operation) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(id)
        .bind(op)
        .execute(&mut **tx)
        .await?;
        sqlx::query_as(
            "SELECT fenced_through, result FROM meetings.apply_ledger \
             WHERE proposal_id = $1 AND operation = $2 FOR UPDATE",
        )
        .bind(id)
        .bind(op)
        .fetch_one(&mut **tx)
        .await
    }

    pub(super) async fn record(
        tx: &mut Tx,
        id: Uuid,
        op: &str,
        value: &Value,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE meetings.apply_ledger SET result = $3 WHERE proposal_id = $1 AND operation = $2",
        )
        .bind(id)
        .bind(op)
        .bind(value)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(super) async fn fence(
        tx: &mut Tx,
        id: Uuid,
        op: &str,
        through: i64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "UPDATE meetings.apply_ledger SET fenced_through = GREATEST(fenced_through, $3) \
             WHERE proposal_id = $1 AND operation = $2",
        )
        .bind(id)
        .bind(op)
        .bind(through)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

impl Handler {
    fn deps(&self) -> Result<&MeetingsDeps, ApplyError> {
        self.late.get().ok_or_else(|| unknown(()))
    }

    /// The ledger transaction: the row is locked until the caller commits.
    async fn begin(
        deps: &MeetingsDeps,
        cx: &Ctx,
        id: ProposalId,
        op: &str,
        attempt_no: Attempt,
    ) -> Result<Result<Tx, Value>, ApplyError> {
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unknown)?;
        let (fence, result) = ledger::lock(&mut tx, id.as_uuid(), op)
            .await
            .map_err(unknown)?;
        if let Some(result) = result {
            tx.rollback().await.map_err(unknown)?;
            return Ok(Err(result));
        }
        if attempt(attempt_no) <= fence {
            return Err(ApplyError::Fenced);
        }
        Ok(Ok(tx))
    }

    async fn validate_recording(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let deps = self.deps()?;
        let (subject, act) = recording_request(view, edits)?;
        let state = recording::state_of(deps, cx, &subject)
            .await
            .map_err(|e| failure(&e))?;
        // An agent's submission is checked when a person decides (that person's rights count).
        if !is_agent(cx.principal()) {
            recording::check(&state, &subject, act).map_err(|e| failure(&e))?;
        }
        let mut current = Map::new();
        current.insert("recording".into(), json!(state.now.as_str()));
        Ok(Validated {
            version: matches!(subject, Subject::Meeting(_)).then_some(state.version),
            fields: vec!["recording".into()],
            field_classes: if state.private {
                vec![DataClass::RecordingsPrivate]
            } else {
                Vec::new()
            },
            current,
            // Review B2: an agent's request is never applied without a person.
            policy_floor: agent_proposal(view).then_some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn validate_draft(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let deps = self.deps()?;
        draft_request(view, edits)?;
        let key = meeting_key(view)?;
        let state = recording::state_of(deps, cx, &Subject::Meeting(key))
            .await
            .map_err(|e| failure(&e))?;
        Ok(Validated {
            version: Some(state.version),
            fields: vec!["title".into(), "body_md".into()],
            field_classes: if state.private {
                vec![DataClass::RecordingsPrivate]
            } else {
                Vec::new()
            },
            current: Map::new(),
            // A draft is always reviewed by the meeting owner.
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn validate_share(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let deps = self.deps()?;
        share_request(view, edits)?;
        let key = meeting_key(view)?;
        let state = recording::state_of(deps, cx, &Subject::Meeting(key))
            .await
            .map_err(|e| failure(&e))?;
        Ok(Validated {
            version: Some(state.version),
            fields: vec!["shared_with".into()],
            field_classes: if state.private {
                vec![DataClass::RecordingsPrivate]
            } else {
                Vec::new()
            },
            current: Map::new(),
            // Review B2 and ADR-0112: an agent never shares a meeting by itself.
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    /// Applies a share through the service method a person's request uses (the deciding person's
    /// rights count). The service is idempotent, so a retry after a crash shares nothing twice.
    async fn apply_share(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let mut tx = match Self::begin(deps, cx, view.id, "apply", call.attempt).await? {
            Ok(tx) => tx,
            Err(result) => return serde_json::from_value(result).map_err(unknown),
        };
        let project = share_request(view, call.edits)?;
        let key = meeting_key(view)?;
        let done = crate::share::share_in_tx(deps, &mut tx, cx, &key, &project)
            .await
            .map_err(|e| failure(&e))?;
        let applied = Applied {
            version: Some(done.version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse: json!({"project": project, "changed": done.changed}),
        };
        let value = serde_json::to_value(&applied).map_err(unknown)?;
        ledger::record(&mut tx, view.id.as_uuid(), "apply", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(applied)
    }

    async fn apply_recording(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let mut tx = match Self::begin(deps, cx, view.id, "apply", call.attempt).await? {
            Ok(tx) => tx,
            Err(result) => return serde_json::from_value(result).map_err(unknown),
        };
        let (subject, act) = recording_request(view, call.edits)?;
        let before = recording::state_of(deps, cx, &subject)
            .await
            .map_err(|e| failure(&e))?;
        if let (Subject::Meeting(_), Some(base)) = (&subject, view.base_version)
            && before.version != base
            && before.now != act
        {
            return Err(ApplyError::Stale {
                current: json!({"version": before.version, "fields": {"recording": before.now.as_str()}}),
            });
        }
        recording::check(&before, &subject, act).map_err(|e| failure(&e))?;
        // The change, its inverse and the ledger result commit together (ADR-0090): a crash
        // before the commit leaves neither, and `settle` reports `NotApplied`.
        let (done, later) = recording::perform_in(deps, cx, &mut tx, &subject, act)
            .await
            .map_err(|e| failure(&e))?;
        let applied = Applied {
            version: matches!(subject, Subject::Meeting(_)).then_some(done.version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse: json!({
                "recording": done.before.as_str(),
                "after": done.after.as_str(),
                "purged": done.purged,
            }),
        };
        let value = serde_json::to_value(&applied).map_err(unknown)?;
        ledger::record(&mut tx, view.id.as_uuid(), "apply", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        after(deps, later).await;
        Ok(applied)
    }

    async fn apply_draft(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let mut tx = match Self::begin(deps, cx, view.id, "apply", call.attempt).await? {
            Ok(tx) => tx,
            Err(result) => return serde_json::from_value(result).map_err(unknown),
        };
        let (title, body) = draft_request(view, call.edits)?;
        let key = meeting_key(view)?;
        let state = recording::state_of(deps, cx, &Subject::Meeting(key.clone()))
            .await
            .map_err(|e| failure(&e))?;
        let meeting: Uuid = view
            .target
            .as_ref()
            .map(|t| t.id)
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "a draft needs a meeting"))?;
        let draft = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.meeting_draft \
               (id, meeting_id, title, body_md, proposal_id, created_by, created_at) \
             VALUES ($1, $2, $3, $4, $5, $6, $7)",
        )
        .bind(draft)
        .bind(meeting)
        .bind(&title)
        .bind(&body)
        .bind(view.id.as_uuid())
        .bind(view.created_by.as_uuid())
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unknown)?;
        let applied = Applied {
            version: Some(state.version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse: json!({"draft_id": draft}),
        };
        let value = serde_json::to_value(&applied).map_err(unknown)?;
        ledger::record(&mut tx, view.id.as_uuid(), "apply", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        Ok(applied)
    }

    async fn revert_recording(
        &self,
        cx: &Ctx,
        call: &RevertCall<'_>,
        tx: &mut Tx,
    ) -> Result<(Version, recording::Later), ApplyError> {
        let deps = self.deps()?;
        let payload: RecordingPayload = parse(&call.view.payload)?;
        let subject = match payload.series {
            Some(id) => Subject::Series(id),
            None => Subject::Meeting(meeting_key(call.view)?),
        };
        let inverse = &call.applied.inverse;
        let before = inverse["recording"]
            .as_str()
            .and_then(Act::parse)
            .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid recording inverse"))?;
        let after = inverse["after"].as_str().and_then(Act::parse);
        if inverse["purged"].as_bool() == Some(true) {
            // The purge removed the imported content for good.
            return Err(ApplyError::Unsupported);
        }
        let state = recording::state_of(deps, cx, &subject)
            .await
            .map_err(|e| failure(&e))?;
        let moved = Some(state.now) != after
            || (matches!(subject, Subject::Meeting(_))
                && call.applied.version.is_some_and(|v| v != state.version));
        if moved {
            return Err(ApplyError::Conflict {
                current: json!({"version": state.version, "recording": state.now.as_str()}),
            });
        }
        recording::check(&state, &subject, before).map_err(|e| failure(&e))?;
        recording::perform_in(deps, cx, tx, &subject, before)
            .await
            .map(|(d, later)| (d.version, later))
            .map_err(|e| failure(&e))
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::SetRecording => SET_RECORDING,
            Kind::AddDraft => ADD_DRAFT,
            Kind::Share => SHARE,
        }
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityPatch
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        // Review B2. A fresh submission and a person's approval are validated while the proposal
        // is pending; an agent asking for an approved proposal that no person approved is refused.
        if agent_proposal(view) && view.state != ProposalState::Pending {
            require_approval(view)?;
        }
        if is_agent(cx.principal()) && view.state != ProposalState::Pending {
            return Err(refused(
                ErrorCode::Forbidden,
                "an agent cannot decide a proposal",
            ));
        }
        match self.kind {
            Kind::SetRecording => self.validate_recording(cx, view, edits).await,
            Kind::AddDraft => self.validate_draft(cx, view, edits).await,
            Kind::Share => self.validate_share(cx, view, edits).await,
        }
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        // Review B2, before anything else: no recorded person, no change.
        if matches!(self.kind, Kind::SetRecording | Kind::Share) {
            let deps = self.deps()?;
            ensure_enabled(&deps.settings, cx.principal()).map_err(|e| failure(&e))?;
            require_approval(call.view)?;
        }
        match self.kind {
            Kind::SetRecording => self.apply_recording(cx, call).await,
            Kind::AddDraft => self.apply_draft(cx, call).await,
            Kind::Share => self.apply_share(cx, call).await,
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let deps = self.deps()?;
        let view = call.view;
        let mut tx = match Self::begin(deps, cx, view.id, "revert", call.attempt).await? {
            Ok(tx) => tx,
            Err(result) => return serde_json::from_value(result).map_err(unknown),
        };
        let mut later = None;
        let version = match self.kind {
            Kind::SetRecording => {
                let (version, owed) = self.revert_recording(cx, call, &mut tx).await?;
                later = Some(owed);
                Some(version)
            }
            Kind::AddDraft => {
                let draft: Uuid = call.applied.inverse["draft_id"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid draft inverse"))?;
                let key = meeting_key(view)?;
                let state = recording::state_of(deps, cx, &Subject::Meeting(key))
                    .await
                    .map_err(|e| failure(&e))?;
                sqlx::query(
                    "DELETE FROM meetings.meeting_draft WHERE id = $1 AND proposal_id = $2",
                )
                .bind(draft)
                .bind(view.id.as_uuid())
                .execute(&mut *tx)
                .await
                .map_err(unknown)?;
                Some(state.version)
            }
            Kind::Share => {
                let inverse = &call.applied.inverse;
                let project = inverse["project"]
                    .as_str()
                    .ok_or_else(|| refused(ErrorCode::ValidationFailed, "invalid share inverse"))?;
                let key = meeting_key(view)?;
                // A share that was already there before the proposal stays.
                if inverse["changed"].as_bool() == Some(true) {
                    let done = crate::share::unshare_in_tx(deps, &mut tx, cx, &key, project)
                        .await
                        .map_err(|e| failure(&e))?;
                    Some(done.version)
                } else {
                    let state = recording::state_of(deps, cx, &Subject::Meeting(key))
                        .await
                        .map_err(|e| failure(&e))?;
                    Some(state.version)
                }
            }
        };
        let reverted = Reverted {
            version,
            at: cx.now(),
        };
        let value = serde_json::to_value(&reverted).map_err(unknown)?;
        ledger::record(&mut tx, view.id.as_uuid(), "revert", &value)
            .await
            .map_err(unknown)?;
        tx.commit().await.map_err(unknown)?;
        if let Some(later) = later {
            after(deps, later).await;
        }
        Ok(reverted)
    }

    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = || SettleError("Meetings settlement unavailable".into());
        let deps = self.deps().map_err(|_| err())?;
        let cx = Ctx::system("meetings.apply", deps.clock.clone());
        let mut tx = Tx::begin(&deps.db, SCHEMA, &cx).await.map_err(|_| err())?;
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = ledger::lock(&mut tx, id.as_uuid(), name)
            .await
            .map_err(|_| err())?;
        if let Some(value) = value {
            return match op {
                Operation::Apply => serde_json::from_value(value).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(value).map(Settled::Reverted),
            }
            .map_err(|_| err());
        }
        ledger::fence(&mut tx, id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err())?;
        tx.commit().await.map_err(|_| err())?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, _cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        match self.kind {
            Kind::SetRecording => {
                let (_, act) = recording_request(view, view.edits.as_ref())?;
                let (_, proposed) = recording_request(view, None)?;
                let before = view
                    .applied
                    .as_ref()
                    .and_then(|a| a.inverse.get("recording"))
                    .or_else(|| view.validated.as_ref().and_then(|v| v.get("recording")))
                    .or_else(|| {
                        view.payload["changes"]
                            .as_array()
                            .and_then(|c| c.first())
                            .and_then(|c| c.get("before"))
                    })
                    .cloned()
                    .unwrap_or(Value::Null);
                let edited = act != proposed;
                Ok(DiffDoc::EntityPatch {
                    rows: vec![DiffRow {
                        field: "recording".into(),
                        label: "Recording".into(),
                        value_type: DiffValueType::Enum,
                        before,
                        after: json!(act.as_str()),
                        source: None,
                        confidence: None,
                        edited: Some(edited),
                        proposed: edited.then(|| json!(proposed.as_str())),
                    }],
                })
            }
            Kind::Share => {
                let project = share_request(view, view.edits.as_ref())?;
                let proposed = share_request(view, None)?;
                let edited = project != proposed;
                Ok(DiffDoc::EntityPatch {
                    rows: vec![DiffRow {
                        field: "shared_with".into(),
                        label: "Share with project".into(),
                        value_type: DiffValueType::Text,
                        before: Value::Null,
                        after: json!(project),
                        source: None,
                        confidence: None,
                        edited: Some(edited),
                        proposed: edited.then(|| json!(proposed)),
                    }],
                })
            }
            Kind::AddDraft => {
                let (title, body) = draft_request(view, view.edits.as_ref())?;
                let (proposed_title, proposed_body) = draft_request(view, None)?;
                let row = |field: &str, label: &str, vt, after: String, proposed: String| {
                    let edited = after != proposed;
                    DiffRow {
                        field: field.into(),
                        label: label.into(),
                        value_type: vt,
                        before: Value::Null,
                        after: json!(after),
                        source: None,
                        confidence: None,
                        edited: Some(edited),
                        proposed: edited.then(|| json!(proposed)),
                    }
                };
                Ok(DiffDoc::EntityPatch {
                    rows: vec![
                        row(
                            "title",
                            "Draft title",
                            DiffValueType::Text,
                            title,
                            proposed_title,
                        ),
                        row("body_md", "Draft", DiffValueType::Text, body, proposed_body),
                    ],
                })
            }
        }
    }
}
