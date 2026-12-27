//! An agent's mail draft (addendum 2.8, plan Task 12, ADR-0110 section 11 B1): create-then-submit.
//! The draft row and its `MD-n` entity are committed `pending_submit` under a unique submit key
//! first; then one `outreach.send` proposal is filed through the shell (never applied directly)
//! and the draft is marked `proposed` with the proposal's key. A crash between the two is
//! repaired by the retry, which finds the row and files the same proposal again (the proposal's
//! own idempotency key is the submit key). Reads: the on-behalf-of person, administrators and
//! readers of the source, with the body only while the draft is `proposed`.

use serde_json::json;
use uuid::Uuid;
use wrapt_authz::{Action, AuthzError, Resource, Visibility, require, require_admin};
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_core::{Ctx, FieldError, Timestamp};
use wrapt_events::audit::{AuditCategory, AuditDraft, AuditOutcome, record};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};
use wrapt_outreach_api::{
    CreateDraft, DraftStatus, ListDrafts, MODULE, OutreachDraft, OutreachDraftFiled,
    OutreachDraftList, OutreachError, OutreachSendBody, PREFIX, SEND_KIND, SourceKind, SourceRef,
    UserRef,
};
use wrapt_shell_api::{ProposalDraft, ShellError};

use super::validate::{check, fingerprint, subject_kind};
use super::{Service, unavailable};
use crate::fence;
use crate::repo::{self, After, DraftFilter, DraftRow, Message, NewDraft};

const DEFAULT_LIMIT: u32 = 50;
const MAX_LIMIT: u32 = 200;
/// A tool call's idempotency key: 1 to 120 characters.
const MAX_KEY_CHARS: usize = 120;

/// `<source>:<user id>`: the thread or loop run (`TH-1`, `L-3/run-4`), `pat` or `person`, and the
/// accountable user. Scopes "my own drafts" for an agent.
#[must_use]
pub(crate) fn creator_key(cx: &Ctx) -> String {
    let p = cx.principal();
    let source = match (cx.actor(), &p.agent) {
        (Actor::Agent { agent, .. }, _) => agent.reference.to_string(),
        (_, Some(scope)) => scope.subject.to_string(),
        _ if p.kind == PrincipalKind::Pat => "pat".to_owned(),
        _ => "person".to_owned(),
    };
    format!("{source}:{}", cx.actor().user_id())
}

/// Whether the caller is an agent or an external token: it reads only drafts it filed itself.
fn acts_for_someone(cx: &Ctx) -> bool {
    let p = cx.principal();
    p.agent.is_some()
        || p.kind == PrincipalKind::Agent
        || p.kind == PrincipalKind::Pat
        || cx.actor().kind() == wrapt_core::actor::ActorKind::Agent
}

/// The server-derived submit key: `draft:<on_behalf_of>:<tool idempotency_key>`.
#[must_use]
pub(crate) fn submit_key(on_behalf_of: Uuid, key: &str) -> String {
    format!("draft:{on_behalf_of}:{key}")
}

/// What the agent says about why, passed on to the proposal.
struct Rationale {
    reason: Option<String>,
    confidence: Option<f64>,
}

impl Rationale {
    fn check(&self) -> Result<(), OutreachError> {
        if self
            .reason
            .as_ref()
            .is_some_and(|r| r.is_empty() || r.chars().count() > 2000)
        {
            return Err(bad("/reason", "The reason is 1 to 2000 characters."));
        }
        if self
            .confidence
            .is_some_and(|c| !c.is_finite() || !(0.0..=1.0).contains(&c))
        {
            return Err(bad("/confidence", "The confidence is 0 to 1."));
        }
        Ok(())
    }
}

fn bad(pointer: &str, message: &str) -> OutreachError {
    OutreachError::Invalid(vec![FieldError::new(pointer, "invalid_value", message)])
}

fn shell_failure(error: ShellError) -> OutreachError {
    match error {
        ShellError::NotFound => OutreachError::NotFound,
        ShellError::Forbidden | ShellError::PolicyRefused(_) => OutreachError::Forbidden,
        ShellError::IdempotencyKeyReused => OutreachError::IdempotencyKeyReused,
        ShellError::Invalid(message) => {
            tracing::debug!(%message, "the proposal gate refused a draft");
            bad("/", "The review queue refused the draft.")
        }
        other => unavailable(other),
    }
}

fn encode(row: &DraftRow) -> String {
    format!("{}_{}", row.created_at.as_microsecond(), row.id.simple())
}

fn decode(cursor: &str) -> Option<After> {
    let (micros, id) = cursor.split_once('_')?;
    Some(After {
        created_at: Timestamp::from_microsecond(micros.parse().ok()?).ok()?,
        id: Uuid::parse_str(id).ok()?,
    })
}

fn source_of(row: &DraftRow) -> Result<Option<SourceRef>, OutreachError> {
    match (&row.source_kind, &row.source_ref) {
        (Some(kind), Some(reference)) => Ok(Some(SourceRef {
            kind: SourceKind::parse(kind).ok_or_else(|| unavailable("source kind"))?,
            reference: reference.clone(),
        })),
        _ => Ok(None),
    }
}

fn status_of(row: &DraftRow) -> Result<DraftStatus, OutreachError> {
    DraftStatus::parse(&row.status).ok_or_else(|| unavailable("draft status"))
}

impl Service {
    /// Who may file a draft: a person, a token or an agent, never the platform or a guest, and
    /// only with the module's write scope.
    fn drafter(&self, cx: &Ctx) -> Result<UserId, OutreachError> {
        let p = cx.principal();
        if p.is_system() || p.role == Role::Guest {
            return Err(OutreachError::Forbidden);
        }
        require(
            p,
            Action::Write,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|e| match e {
            AuthzError::NotFound | AuthzError::Forbidden(_) => OutreachError::Forbidden,
            other => unavailable(other),
        })?;
        Ok(cx.actor().user_id())
    }

    /// The module-level read check of the drafts: a guest is refused, a scoped token needs the
    /// module's read scope.
    fn draft_read_access(&self, cx: &Ctx) -> Result<(), OutreachError> {
        self.gate(cx)?;
        let p = cx.principal();
        if p.role == Role::Guest && !p.is_system() {
            return Err(OutreachError::Forbidden);
        }
        require(
            p,
            Action::Read,
            &Resource {
                id: Uuid::nil(),
                module: MODULE,
                visibility: Visibility::Org,
                acl_principals: &[],
                data_class: None,
            },
        )
        .map_err(|e| match e {
            AuthzError::NotFound | AuthzError::Forbidden(_) => OutreachError::Forbidden,
            other => unavailable(other),
        })
    }

    /// The active administrators, who may read every draft.
    async fn admin_ids(&self) -> Result<Vec<Uuid>, OutreachError> {
        let system = Ctx::system("outreach.draft", self.deps.clock.clone());
        let mut admins = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .deps
                .identity
                .list_users(&system, after, wrapt_identity::USER_PAGE_MAX)
                .await
                .map_err(unavailable)?;
            admins.extend(
                page.users
                    .iter()
                    .filter(|u| {
                        u.role == Role::Admin && u.status == wrapt_identity::UserStatus::Active
                    })
                    .map(|u| u.id.as_uuid()),
            );
            match page.next {
                Some(next) => after = Some(next),
                None => break,
            }
        }
        Ok(admins)
    }

    /// The source checks of a draft, as the on-behalf-of person's caller, with the pointers of the
    /// tool's arguments.
    async fn draft_sources(
        &self,
        cx: &Ctx,
        body: &OutreachSendBody,
    ) -> Result<wrapt_outreach_api::SourceInfo, OutreachError> {
        let mut info = wrapt_outreach_api::SourceInfo::default();
        if let Some(source) = &body.source_ref {
            info = self.source_info(cx, source, "/source_ref").await?;
        }
        let mut seen = std::collections::BTreeSet::new();
        for (i, key) in body.subject_refs.iter().enumerate() {
            let Some(kind) = subject_kind(key) else {
                continue;
            };
            if seen.insert(key.as_str()) {
                let subject = SourceRef {
                    kind,
                    reference: key.clone(),
                };
                self.source_info(cx, &subject, &format!("/subject_refs/{i}"))
                    .await?;
            }
        }
        Ok(info)
    }

    pub(crate) async fn create_in(
        &self,
        cx: &Ctx,
        command: CreateDraft,
    ) -> Result<OutreachDraftFiled, OutreachError> {
        self.gate(cx)?;
        let me = self.drafter(cx)?;
        let on_behalf_of = command.on_behalf_of.unwrap_or(me);
        // An agent (or anyone) drafts only for the person it answers to.
        if on_behalf_of != me {
            return Err(OutreachError::Forbidden);
        }
        let key = command.idempotency_key.trim();
        if key.is_empty() || key.chars().count() > MAX_KEY_CHARS {
            return Err(bad(
                "/idempotency_key",
                "The idempotency key is 1 to 120 characters.",
            ));
        }
        let rationale = Rationale {
            reason: command.reason.map(|r| r.trim().to_owned()),
            confidence: command.confidence,
        };
        rationale.check()?;
        let body = OutreachSendBody {
            to: command.to,
            cc: command.cc,
            subject: command.subject,
            body_md: command.body_md,
            source_ref: command.source_ref,
            subject_refs: command.subject_refs,
        };
        let problems = check(&body);
        if !problems.is_empty() {
            return Err(OutreachError::Invalid(problems));
        }
        let submit = submit_key(on_behalf_of.as_uuid(), key);
        let fp = fingerprint(&body);
        // A retry finds its row before any source is read again.
        let mut tx = self.begin_read(cx).await?;
        let found = repo::draft_by_submit_key(&mut tx, &submit)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let row = if let Some(row) = found {
            if row.fingerprint != fp {
                return Err(OutreachError::IdempotencyKeyReused);
            }
            row
        } else {
            let info = self.draft_sources(cx, &body).await?;
            let project = self.row_project(cx, &info, true).await?;
            self.store(cx, me, &body, &info, &submit, &fp, project)
                .await?
        };
        self.file(cx, row, &rationale).await
    }

    /// Commits the `pending_submit` draft and its graph entity, once per submit key.
    #[allow(clippy::too_many_arguments)]
    async fn store(
        &self,
        cx: &Ctx,
        me: UserId,
        body: &OutreachSendBody,
        info: &wrapt_outreach_api::SourceInfo,
        submit: &str,
        fp: &str,
        project: Uuid,
    ) -> Result<DraftRow, OutreachError> {
        let readers = self.readers(cx, info, me.as_uuid()).await?;
        let admins = self.admin_ids().await?;
        let mut principals = vec![me.as_uuid()];
        for p in admins.into_iter().chain(readers) {
            if !principals.contains(&p) {
                principals.push(p);
            }
        }
        let mut tx = self.begin(cx).await?;
        repo::lock_submit_key(&mut tx, submit)
            .await
            .map_err(unavailable)?;
        if let Some(row) = repo::draft_by_submit_key(&mut tx, submit)
            .await
            .map_err(unavailable)?
        {
            tx.rollback().await.map_err(unavailable)?;
            return if row.fingerprint == fp {
                Ok(row)
            } else {
                Err(OutreachError::IdempotencyKeyReused)
            };
        }
        let id = Uuid::now_v7();
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: PREFIX,
                    title: body.subject.clone(),
                    chip_state: Some(DraftStatus::PendingSubmit.as_str().to_owned()),
                    acl: Acl {
                        visibility: Visibility::Restricted,
                        principals: principals.clone(),
                        data_class: None,
                    },
                },
                Some(project),
            )
            .await
            .map_err(unavailable)?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        let message = Message {
            to: &body.to,
            cc: &body.cc,
            subject: &body.subject,
            body_md: &body.body_md,
        };
        let creator = creator_key(cx);
        repo::draft_insert(
            &mut tx,
            &NewDraft {
                id,
                number,
                on_behalf_of: me.as_uuid(),
                created_by: cx.actor().user_id().as_uuid(),
                creator_key: &creator,
                acl_principals: &principals,
                message: &message,
                source_kind: body.source_ref.as_ref().map(|s| s.kind.as_str()),
                source_ref: body.source_ref.as_ref().map(|s| s.reference.as_str()),
                campaign_ref: info.campaign_ref.as_deref(),
                subject_refs: &body.subject_refs,
                visibility_ref: info.visibility_ref.as_deref(),
                visibility_entity_id: info.visibility_entity_id,
                data_classes: &info.data_classes,
                submit_key: submit,
                fingerprint: fp,
                project,
                at: cx.now(),
            },
        )
        .await
        .map_err(unavailable)?;
        let drafted = AuditDraft::new(
            AuditCategory::DomainWrite,
            "outreach.draft.stored",
            AuditOutcome::Success,
        )
        .details(json!({
            "draft": key.to_string(),
            "on_behalf_of": me.as_uuid().to_string(),
            "creator": creator,
            "domains": super::validate::domains(&body.to, &body.cc),
        }));
        if let Err(error) = record(&mut tx, drafted).await {
            tracing::warn!(%error, "the outreach audit entry could not be written");
        }
        let row = repo::draft_by_id(&mut tx, id)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("the stored draft"))?;
        tx.commit().await.map_err(unavailable)?;
        Ok(row)
    }

    /// Files (or refiles) the proposal of a stored draft and marks it `proposed`.
    async fn file(
        &self,
        cx: &Ctx,
        row: DraftRow,
        rationale: &Rationale,
    ) -> Result<OutreachDraftFiled, OutreachError> {
        match status_of(&row)? {
            DraftStatus::PendingSubmit => {}
            DraftStatus::Expired => return Err(OutreachError::IdempotencyKeyReused),
            DraftStatus::Proposed | DraftStatus::Sent | DraftStatus::Rejected => {
                return Self::filed(&row);
            }
        }
        let text = row
            .body_md
            .clone()
            .ok_or_else(|| unavailable("a pending draft has no body"))?;
        let gate = self
            .deps
            .gate
            .get()
            .cloned()
            .ok_or_else(|| unavailable("the proposal gate is not bound"))?;
        let draft = ProposalDraft {
            kind: SEND_KIND.to_owned(),
            target_ref: Some(
                row.key()
                    .parse()
                    .map_err(|_| unavailable("the draft key"))?,
            ),
            payload: json!({
                "channel": "email",
                "to": row.to,
                "cc": row.cc,
                "subject": row.subject,
                "text": text,
                // The mail's own source lives here and in the draft row; C8 derives the
                // proposal's provenance from the caller's credential (review answer M2).
                "source_ref": source_of(&row)?,
                "subject_refs": row.subject_refs,
                "on_behalf_of": row.on_behalf_of,
            }),
            rationale_md: rationale.reason.clone(),
            sources: Vec::new(),
            confidence: rationale.confidence,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: row.submit_key.clone(),
            test: false,
            acl: None,
            review_required: true,
            project: None,
        };
        // The shell call and the write that records it sit inside the fence hold: a purge waits
        // for them, and a purge that has set the fence stops the proposal from being filed.
        let hold = fence::hold(&self.deps.db, cx)
            .await?
            .ok_or(OutreachError::Unavailable)?;
        let submitted = gate.submit(cx, draft).await.map_err(shell_failure)?;
        let proposal = submitted.proposal.key.to_string();
        let mut tx = self.begin_with(cx, Some(&hold)).await?;
        if repo::draft_proposed(&mut tx, row.id, &proposal, cx.now())
            .await
            .map_err(unavailable)?
        {
            self.deps
                .graph
                .update_entity(
                    &mut tx,
                    row.id,
                    EntityMetaPatch {
                        chip_state: Some(Some(DraftStatus::Proposed.as_str().to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(unavailable)?;
        }
        let now = repo::draft_by_id(&mut tx, row.id)
            .await
            .map_err(unavailable)?
            .ok_or_else(|| unavailable("the stored draft"))?;
        tx.commit().await.map_err(unavailable)?;
        hold.release().await?;
        Self::filed(&now)
    }

    fn filed(row: &DraftRow) -> Result<OutreachDraftFiled, OutreachError> {
        Ok(OutreachDraftFiled {
            draft: row.key(),
            proposal: row
                .proposal_ref
                .clone()
                .ok_or_else(|| unavailable("a filed draft has no proposal"))?,
            status: status_of(row)?,
        })
    }

    async fn name_of(&self, user: Uuid) -> Result<String, OutreachError> {
        Ok(self
            .deps
            .identity
            .user(UserId::from_uuid(user))
            .await
            .map_err(unavailable)?
            .map_or_else(|| "Unknown person".to_owned(), |u| u.display_name))
    }

    async fn draft_dto(&self, row: &DraftRow) -> Result<OutreachDraft, OutreachError> {
        let status = status_of(row)?;
        Ok(OutreachDraft {
            id: row.id,
            key: row.key(),
            status,
            to: row.to.clone(),
            cc: row.cc.clone(),
            subject: row.subject.clone(),
            body_md: if status == DraftStatus::Proposed {
                row.body_md.clone()
            } else {
                None
            },
            proposal: row.proposal_ref.clone(),
            source_ref: source_of(row)?,
            on_behalf_of: UserRef {
                id: UserId::from_uuid(row.on_behalf_of),
                name: self.name_of(row.on_behalf_of).await?,
            },
            created_at: row.created_at,
        })
    }

    pub(crate) async fn list_drafts_in(
        &self,
        cx: &Ctx,
        query: ListDrafts,
    ) -> Result<OutreachDraftList, OutreachError> {
        self.draft_read_access(cx)?;
        let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
        if !(1..=MAX_LIMIT).contains(&limit) {
            return Err(bad("/limit", "The limit is 1 to 200."));
        }
        let after = match query.cursor.as_deref() {
            None => None,
            Some(c) => {
                Some(decode(c).ok_or_else(|| bad("/cursor", "Not a cursor this list gave."))?)
            }
        };
        let status = query.status.map(DraftStatus::as_str);
        let own = creator_key(cx);
        let projects = self.scope(cx).await?;
        let mut tx = self.begin_read(cx).await?;
        let mut rows = repo::draft_list(
            &mut tx,
            &DraftFilter {
                reader: cx.principal().user_id.as_uuid(),
                all: require_admin(cx.principal()).is_ok() && !acts_for_someone(cx),
                creator_key: acts_for_someone(cx).then_some(own.as_str()),
                status,
                after,
                limit: i64::from(limit) + 1,
                projects,
            },
        )
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut readable = Vec::with_capacity(rows.len());
        for row in rows.drain(..) {
            if self.may_read_draft(cx, &row).await {
                readable.push(row);
            }
        }
        let mut rows = readable;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next_cursor = if more { rows.last().map(encode) } else { None };
        let mut items = Vec::with_capacity(rows.len());
        for row in &rows {
            items.push(self.draft_dto(row).await?);
        }
        Ok(OutreachDraftList { items, next_cursor })
    }

    /// Whether the caller may read the draft now: the person it is for, a current administrator,
    /// or someone who can read its source today. The principals stored at filing time are only a
    /// pre-filter: a removed source reader or a demoted administrator loses the draft at once.
    async fn may_read_draft(&self, cx: &Ctx, row: &repo::DraftRow) -> bool {
        let p = cx.principal();
        let me = p.user_id.as_uuid();
        let mine = row.on_behalf_of == me;
        // An agent or token reads only what it filed itself, for the person it acts for.
        if acts_for_someone(cx) {
            return row.creator_key == creator_key(cx) && mine;
        }
        if mine || require_admin(p).is_ok() {
            return true;
        }
        match source_of(row) {
            Ok(Some(source)) => self.deps.sources.check(cx, &source).await.is_ok(),
            _ => false,
        }
    }

    pub(crate) async fn get_draft_in(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<OutreachDraft, OutreachError> {
        self.draft_read_access(cx)?;
        let mut tx = self.begin_read(cx).await?;
        let found = if let Ok(id) = Uuid::parse_str(key) {
            repo::draft_by_id(&mut tx, id).await
        } else {
            let number = key
                .strip_prefix(PREFIX.as_str())
                .and_then(|r| r.strip_prefix('-'))
                .and_then(|n| n.parse::<i64>().ok())
                .filter(|n| *n > 0);
            match number {
                Some(n) => repo::draft_by_number(&mut tx, n).await,
                None => Ok(None),
            }
        }
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let row = found.ok_or(OutreachError::NotFound)?;
        if !Self::reaches(cx, row.project_id) || !self.may_read_draft(cx, &row).await {
            return Err(OutreachError::NotFound);
        }
        self.draft_dto(&row).await
    }

    /// One pass of the draft sweeper: drafts that never reached review within the hour expire and
    /// lose their body. Returns how many closed.
    pub(crate) async fn expire_pending(&self, before: Timestamp) -> Result<u32, OutreachError> {
        let system = Ctx::system(crate::jobs::SWEEP, self.deps.clock.clone());
        let mut tx = self.begin_read(&system).await?;
        let stale = repo::stale_pending(&mut tx, before, 100)
            .await
            .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut closed = 0;
        for id in stale {
            let mut tx = self.begin(&system).await?;
            self.close_draft(&mut tx, id, DraftStatus::Expired.as_str(), system.now())
                .await?;
            tx.commit().await.map_err(unavailable)?;
            closed += 1;
        }
        Ok(closed)
    }
}
