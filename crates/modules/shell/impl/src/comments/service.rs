//! The comment service (plan D10): reads that carry the visibility predicate, writes that lock
//! what they authorize, mentions and the comment events in the writing transaction.
//!
//! Lock order, everywhere: the comment row, then the subject entity (`FOR UPDATE`, which the
//! graph's mention sync takes anyway), so two writers of one subject queue instead of
//! deadlocking.

use std::collections::BTreeSet;
use std::sync::Arc;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use uuid::Uuid;
use wrapt_authz::{Action, Decision, Resource, decide, module_readable};
use wrapt_core::actor::{Actor, ActorKind};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Access, EntityAcl, ResolveState};
use wrapt_shell_api::events::{
    COMMENT_CLOSED, COMMENT_CREATED, COMMENT_DELETED, COMMENT_EDITED, COMMENT_REOPENED,
    CommentEventV1,
};
use wrapt_shell_api::{
    Comment, CommentAnchor, CommentId, CommentPage, CommentPolicy, CommentService, NewComment,
    ShellError,
};

use super::mentions::extract_handles;
use super::repo::{self, After, CommentRow, NewRow};
use crate::ShellDeps;
use crate::inbox::internal;

/// The longest body of a comment, in bytes (the table's check).
pub(crate) const MAX_BODY_BYTES: usize = 65_536;
/// The largest page of a thread.
pub(crate) const MAX_LIMIT: u32 = 200;
/// The page size when the caller names none.
pub(crate) const DEFAULT_LIMIT: u32 = 50;

/// The comment service over the platform handles.
#[derive(Clone)]
pub(crate) struct Store {
    pub(crate) deps: ShellDeps,
}

impl std::fmt::Debug for Store {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Store").finish_non_exhaustive()
    }
}

/// Encodes the position after `row` as an opaque cursor.
fn encode_cursor(row: &CommentRow) -> String {
    position_cursor(row.created_at, row.id)
}

/// Continues exactly after a comment retained by a budget-limited MCP result.
pub(crate) fn comment_cursor(comment: &Comment) -> String {
    position_cursor(comment.created_at, comment.id.as_uuid())
}

fn position_cursor(created_at: Timestamp, id: Uuid) -> String {
    let body = serde_json::json!({ "t": created_at.as_microsecond(), "i": id });
    URL_SAFE_NO_PAD.encode(body.to_string())
}

/// Decodes a cursor issued by [`encode_cursor`].
///
/// # Errors
/// [`ShellError::Invalid`] for anything else.
pub(crate) fn decode_cursor(text: &str) -> Result<After, ShellError> {
    let bad = || ShellError::Invalid("the cursor is not valid".to_owned());
    let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| bad())?;
    let body: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| bad())?;
    let micros = body
        .get("t")
        .and_then(serde_json::Value::as_i64)
        .ok_or_else(bad)?;
    let id = body
        .get("i")
        .and_then(serde_json::Value::as_str)
        .and_then(|s| s.parse::<Uuid>().ok())
        .ok_or_else(bad)?;
    let created_at = Timestamp::from_microsecond(micros).map_err(|_| bad())?;
    Ok(After { created_at, id })
}

fn check_body(body: &str) -> Result<(), ShellError> {
    if body.trim().is_empty() {
        return Err(ShellError::Invalid("the comment is empty".to_owned()));
    }
    if body.len() > MAX_BODY_BYTES {
        return Err(ShellError::Invalid(format!(
            "the comment is longer than {MAX_BODY_BYTES} bytes"
        )));
    }
    Ok(())
}

fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent
        || cx.principal().plugin_id.is_some()
        || cx.actor().kind() == ActorKind::Agent
}

/// The run reference of the agent acting, if one does.
fn agent_ref(cx: &Ctx) -> Option<Ref> {
    match cx.actor() {
        Actor::Agent { agent, .. } => Some(agent.reference.clone()),
        _ => cx
            .principal()
            .agent
            .as_ref()
            .map(|scope| scope.subject.clone()),
    }
}

/// The ACL snapshot an event about `acl`'s entity carries.
fn snapshot(acl: &EntityAcl) -> AclSnapshot {
    acl.snapshot()
}

/// Requires `Action::Comment` on the entity (its current policy): readable, the token's
/// `comments:write` and the role.
fn require_comment(principal: &Principal, id: Uuid, acl: &EntityAcl) -> Result<(), ShellError> {
    let decision = decide(
        principal,
        Action::Comment,
        &Resource {
            id,
            module: &acl.module,
            visibility: acl.acl.visibility,
            acl_principals: &acl.acl.principals,
            data_class: acl.acl.data_class,
        },
    );
    match decision {
        Decision::Allow => Ok(()),
        Decision::NotFound => Err(ShellError::NotFound),
        Decision::Forbidden(_) => Err(ShellError::Forbidden),
    }
}

/// What a write needs of the subject once it is locked.
struct Subj {
    id: Uuid,
    reference: Ref,
    acl: EntityAcl,
}

/// What the subject's module said about a comment write, asked before the writing transaction
/// opened. A module's policy reads its own tables through its own connection, so asking it while
/// this module's transaction holds one is a second checkout from the pool: a busy pool could be
/// held entirely by requests that each wait for a second connection until the checkout times
/// out. The answers, errors included, are used at the place the policy was always consulted.
struct Verdict {
    subject: Uuid,
    reference: Ref,
    may: Result<bool, ShellError>,
    /// The module's recipients of a new root comment, before the author and the mentioned are
    /// removed; asked only for a new root comment the policy allows.
    recipients: Option<Result<Vec<UserId>, ShellError>>,
}

/// What a new comment learns before its transaction opens: see [`Store::prepare_create`].
pub(crate) struct Prepared {
    mentioned: Vec<UserId>,
    verdict: Option<Verdict>,
}

impl Store {
    /// The module's own comment rule for the subject's reference, if one is registered.
    fn policy_for(&self, reference: &Ref) -> Option<&Arc<dyn CommentPolicy>> {
        let wrapt_core::refs::Ref::Key(key) = reference else {
            return None;
        };
        self.deps.registry.comment_policy(key.key.prefix())
    }

    /// Asks the policy of the subject (`id`, `reference`) while no transaction is held.
    async fn ask_policy(
        &self,
        cx: &Ctx,
        id: Uuid,
        reference: Ref,
        recipients: bool,
    ) -> Option<Verdict> {
        let policy = self.policy_for(&reference)?;
        let target = wrapt_shell_api::Target {
            reference: reference.clone(),
            id,
        };
        let may = policy.may_comment(cx, &target).await;
        let recipients = if recipients && may == Ok(true) {
            Some(policy.recipients_of_new_comment(cx, &target).await)
        } else {
            None
        };
        Some(Verdict {
            subject: id,
            reference,
            may,
            recipients,
        })
    }

    /// Everything a new comment needs that takes a connection of its own: the people its body
    /// mentions and the subject module's policy (looked up in a short transaction that is closed
    /// before the policy is asked). Call it before the writing transaction begins and pass the
    /// result to [`Self::create_comment_in`]. A subject that does not resolve here gets no
    /// verdict, and the writing transaction decides and answers as before.
    pub(crate) async fn prepare_create(
        &self,
        cx: &Ctx,
        new: &NewComment,
    ) -> Result<Prepared, ShellError> {
        check_body(&new.body_md)?;
        let mentioned = self.mentioned(&new.body_md).await?;
        // The subject is resolved first and the policy chosen by its canonical reference: an
        // alias or a merged entity leads to a subject of another prefix.
        let mut verdict = None;
        let mut tx = self.begin(cx).await?;
        let found = self.resolve(&mut tx, cx.principal(), &new.subject).await;
        tx.rollback().await.map_err(internal)?;
        if let Ok((id, reference)) = found {
            verdict = self
                .ask_policy(cx, id, reference, new.parent_id.is_none())
                .await;
        }
        Ok(Prepared { mentioned, verdict })
    }

    /// The policy's answer for the subject of an existing comment (edit and close), asked while
    /// no transaction is held. `None` when the comment is not readable or has no policy.
    async fn comment_verdict(&self, cx: &Ctx, id: CommentId) -> Option<Verdict> {
        let mut tx = self.begin(cx).await.ok()?;
        let found = repo::readable_subject(&mut tx, cx.principal(), id.as_uuid()).await;
        tx.rollback().await.ok()?;
        let (subject, reference) = found.ok()??;
        let reference: Ref = reference.parse().ok()?;
        self.ask_policy(cx, subject, reference, false).await
    }

    /// Requires the module's own comment rule for the subject, if one is registered: from
    /// `verdict` when it was asked about this subject before the transaction, else asked now.
    async fn require_policy(
        &self,
        cx: &Ctx,
        subject: &Subj,
        verdict: Option<&Verdict>,
    ) -> Result<(), ShellError> {
        let Some(policy) = self.policy_for(&subject.reference) else {
            return Ok(());
        };
        let may = match verdict {
            Some(v) if v.subject == subject.id && v.reference == subject.reference => {
                v.may.clone()?
            }
            _ => {
                let target = wrapt_shell_api::Target {
                    reference: subject.reference.clone(),
                    id: subject.id,
                };
                policy.may_comment(cx, &target).await?
            }
        };
        if may {
            Ok(())
        } else {
            Err(ShellError::Forbidden)
        }
    }

    async fn begin(&self, cx: &Ctx) -> Result<Tx, ShellError> {
        Tx::begin(&self.deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)
    }

    /// The people `@handle`s in `body` name (active users only).
    async fn mentioned(&self, body: &str) -> Result<Vec<UserId>, ShellError> {
        let handles = extract_handles(body);
        if handles.is_empty() {
            return Ok(Vec::new());
        }
        let refs: Vec<&str> = handles.iter().map(String::as_str).collect();
        let found = self
            .deps
            .identity
            .users_by_handle(&refs)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "identity lookup failed");
                ShellError::Unavailable("identity".to_owned())
            })?;
        let mut users: Vec<UserId> = found.into_values().collect();
        users.sort();
        users.dedup();
        Ok(users)
    }

    /// Resolves `subject` for the caller to a live entity and its canonical reference (a merged
    /// entity's reference leads to its survivor).
    pub(crate) async fn resolve(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        subject: &Ref,
    ) -> Result<(Uuid, Ref), ShellError> {
        let mut reference = subject.clone();
        for _ in 0..2 {
            let found = self
                .deps
                .graph
                .resolve_one(tx, principal, &reference)
                .await
                .map_err(internal)?;
            match (found.state, found.id) {
                (ResolveState::Active | ResolveState::Archived, Some(id)) => {
                    if found.module.as_deref() == Some("review") {
                        return Err(ShellError::Invalid(
                            "discuss a proposal in its decision note".into(),
                        ));
                    }
                    let canonical = found.canonical_ref.unwrap_or(found.reference);
                    return Ok((id, canonical));
                }
                (ResolveState::Merged, _) => match found.canonical_ref {
                    Some(next) => reference = next,
                    None => return Err(ShellError::NotFound),
                },
                _ => return Err(ShellError::NotFound),
            }
        }
        Err(ShellError::NotFound)
    }

    /// Locks the subject entity and reads its current ACL for the caller.
    async fn lock_subject(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        id: Uuid,
        reference: Ref,
    ) -> Result<Subj, ShellError> {
        self.deps
            .graph
            .lock_entity_row(tx, id)
            .await
            .map_err(internal)?;
        let mut acls = self
            .deps
            .graph
            .entity_acl(tx, principal, &[id])
            .await
            .map_err(internal)?;
        let acl = acls.remove(&id).ok_or(ShellError::NotFound)?;
        Ok(Subj { id, reference, acl })
    }

    /// Writes the mention links and user mentions of the comment's current body.
    async fn sync_mentions(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        subject: Uuid,
        comment: Uuid,
        body: &str,
        users: &[UserId],
    ) -> Result<(), ShellError> {
        let field = format!("comment:{comment}");
        self.deps
            .graph
            .sync_mentions_in_markdown(tx, Access::Viewer(cx.principal()), subject, &field, body)
            .await
            .map_err(internal)?;
        self.deps
            .graph
            .sync_user_mentions(tx, subject, &field, users)
            .await
            .map_err(internal)?;
        Ok(())
    }

    async fn emit(
        &self,
        tx: &mut Tx,
        event_type: &str,
        subject: &Subj,
        payload: &CommentEventV1,
        client_key: Option<&str>,
    ) -> Result<(), ShellError> {
        let mut draft = EventDraft::new(
            event_type,
            Subject {
                reference: subject.reference.clone(),
                id: subject.id,
                version: None,
            },
            payload,
            snapshot(&subject.acl),
        )
        .map_err(internal)?;
        if let Some(key) = client_key {
            draft = draft.client_key(key);
        }
        self.deps.events.emit(tx, draft).await.map_err(internal)?;
        Ok(())
    }

    /// Lists a thread; see [`CommentService::list`].
    pub(crate) async fn list_comments(
        &self,
        cx: &Ctx,
        subject: &Ref,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<CommentPage, ShellError> {
        let principal = cx.principal();
        if !module_readable(principal, "comments") {
            return Err(ShellError::NotFound);
        }
        let after = cursor.map(decode_cursor).transpose()?;
        let limit = limit.clamp(1, MAX_LIMIT);
        let mut tx = self.begin(cx).await?;
        let (subject_id, _) = self.resolve(&mut tx, principal, subject).await?;
        let mut rows =
            repo::list(&mut tx, principal, subject_id, after, i64::from(limit) + 1).await?;
        tx.rollback().await.map_err(internal)?;
        let more = rows.len() > limit as usize;
        rows.truncate(limit as usize);
        let next = if more {
            rows.last().map(encode_cursor)
        } else {
            None
        };
        let comments = rows
            .into_iter()
            .map(CommentRow::into_comment)
            .collect::<Result<Vec<_>, _>>()?;
        Ok(CommentPage { comments, next })
    }

    /// Writes a comment; see [`CommentService::create`]. `client_key` is the request's
    /// `Idempotency-Key`, echoed on the event.
    pub(crate) async fn create_comment(
        &self,
        cx: &Ctx,
        new: NewComment,
        client_key: Option<&str>,
    ) -> Result<Comment, ShellError> {
        // The mention lookup and the subject's policy take connections of their own, so they run
        // before this one is held.
        let prepared = self.prepare_create(cx, &new).await?;
        let mut tx = self.begin(cx).await?;
        let comment = self
            .create_comment_in(&mut tx, cx, new, prepared, client_key)
            .await?;
        tx.commit().await.map_err(internal)?;
        Ok(comment)
    }

    /// Uses the REST writing path inside the caller's transaction, including the MCP ledger.
    /// `prepared` comes from [`Self::prepare_create`], called before the transaction began.
    pub(crate) async fn create_comment_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        new: NewComment,
        prepared: Prepared,
        client_key: Option<&str>,
    ) -> Result<Comment, ShellError> {
        let Prepared { mentioned, verdict } = prepared;
        check_body(&new.body_md)?;
        if let Some(anchor) = &new.anchor {
            anchor.validate()?;
            if new.parent_id.is_some() {
                return Err(ShellError::Invalid(
                    "a reply carries no anchor; it joins the thread of its root".to_owned(),
                ));
            }
        }
        let anchor = new.anchor.as_ref().map(CommentAnchor::to_value);
        let principal = cx.principal();
        let (subject_id, reference) = self.resolve(tx, principal, &new.subject).await?;
        let subject = self
            .lock_subject(tx, principal, subject_id, reference)
            .await?;
        require_comment(principal, subject_id, &subject.acl)?;
        self.require_policy(cx, &subject, verdict.as_ref()).await?;
        crate::access::require_direct_write(principal, "comments")?;

        // A reply attaches to the root of its thread; the root must belong to this subject.
        let root = match new.parent_id {
            None => None,
            Some(parent) => {
                let invalid =
                    || ShellError::Invalid("the parent comment is not on this subject".to_owned());
                let (parent_subject, parent_root) = repo::parent_of(tx, parent.as_uuid())
                    .await?
                    .ok_or_else(invalid)?;
                if parent_subject != subject_id {
                    return Err(invalid());
                }
                Some(parent_root.unwrap_or_else(|| parent.as_uuid()))
            }
        };

        let id = Uuid::now_v7();
        let author = cx.actor().user_id();
        let via = (cx.actor().kind() != ActorKind::User)
            .then(|| serde_json::to_value(cx.actor()))
            .transpose()
            .map_err(internal)?;
        let subject_ref = subject.reference.to_string();
        let row = repo::insert(
            tx,
            &NewRow {
                id,
                subject_id,
                subject_ref: &subject_ref,
                parent_id: root,
                anchor: anchor.as_ref(),
                body_md: &new.body_md,
                author_user_id: author.as_uuid(),
                author_via: via.as_ref(),
                now: cx.now(),
            },
        )
        .await?;
        self.sync_mentions(tx, cx, subject_id, id, &new.body_md, &mentioned)
            .await?;

        // Who a reply tells: the thread's participants, minus the author and the people the
        // comment mentions (they get a mention item instead).
        let reply_recipients = match root {
            None => Vec::new(),
            Some(root) => {
                let skip: BTreeSet<Uuid> = mentioned
                    .iter()
                    .map(wrapt_core::id::UserId::as_uuid)
                    .chain([author.as_uuid()])
                    .collect();
                repo::thread_authors(tx, root)
                    .await?
                    .into_iter()
                    .filter(|u| !skip.contains(u))
                    .map(UserId::from_uuid)
                    .collect()
            }
        };
        // A new root comment also tells the people the subject's module names (a board's
        // owner), minus the author and the mentioned.
        let subject_recipients = if root.is_none() {
            self.subject_recipients(cx, &subject, verdict.as_ref(), author, &mentioned)
                .await?
        } else {
            Vec::new()
        };
        let payload = CommentEventV1 {
            id: CommentId::from_uuid(id),
            parent_id: root.map(CommentId::from_uuid),
            author_user_id: author,
            mentioned_user_ids: mentioned,
            reply_recipient_ids: reply_recipients,
            subject_recipient_ids: subject_recipients,
        };
        self.emit(tx, COMMENT_CREATED, &subject, &payload, client_key)
            .await?;
        row.into_comment()
    }

    /// Edits a comment; see [`CommentService::edit`].
    pub(crate) async fn edit_comment(
        &self,
        cx: &Ctx,
        id: CommentId,
        body_md: String,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<Comment, ShellError> {
        check_body(&body_md)?;
        let principal = cx.principal();
        let mentioned = self.mentioned(&body_md).await?;
        let verdict = self.comment_verdict(cx, id).await;
        let mut tx = self.begin(cx).await?;
        let row = repo::lock_readable(&mut tx, principal, id.as_uuid())
            .await?
            .ok_or(ShellError::NotFound)?;
        let subject = self.subject_of(&mut tx, principal, &row).await?;
        require_comment(principal, subject.id, &subject.acl)?;
        self.require_policy(cx, &subject, verdict.as_ref()).await?;
        crate::access::require_direct_write(principal, "comments")?;
        if !self.may_edit(cx, &row) {
            return Err(ShellError::Forbidden);
        }
        if row.deleted_at.is_some() {
            return Err(ShellError::Conflict("the comment was deleted".to_owned()));
        }
        if expected.is_some_and(|v| v != row.version) {
            return Err(ShellError::VersionConflict);
        }
        let updated = repo::set_body(&mut tx, row.id, &body_md, cx.now()).await?;
        self.sync_mentions(&mut tx, cx, subject.id, row.id, &body_md, &mentioned)
            .await?;
        let payload = CommentEventV1 {
            id,
            parent_id: row.parent_id.map(CommentId::from_uuid),
            author_user_id: UserId::from_uuid(row.author_user_id),
            mentioned_user_ids: mentioned,
            reply_recipient_ids: Vec::new(),
            subject_recipient_ids: Vec::new(),
        };
        self.emit(&mut tx, COMMENT_EDITED, &subject, &payload, client_key)
            .await?;
        tx.commit().await.map_err(internal)?;
        updated.into_comment()
    }

    /// Deletes a comment; see [`CommentService::delete`].
    pub(crate) async fn delete_comment(
        &self,
        cx: &Ctx,
        id: CommentId,
        expected: Option<Version>,
        client_key: Option<&str>,
    ) -> Result<(), ShellError> {
        let principal = cx.principal();
        let mut tx = self.begin(cx).await?;
        let row = repo::lock_readable(&mut tx, principal, id.as_uuid())
            .await?
            .ok_or(ShellError::NotFound)?;
        let subject = self.subject_of(&mut tx, principal, &row).await?;
        require_comment(principal, subject.id, &subject.acl)?;
        // Agents never delete; the author or an admin does.
        if is_agent(cx) {
            return Err(ShellError::Forbidden);
        }
        let author = row.author_user_id == cx.actor().user_id().as_uuid();
        if !author && principal.role != Role::Admin {
            return Err(ShellError::Forbidden);
        }
        if row.deleted_at.is_some() {
            tx.rollback().await.map_err(internal)?;
            return Ok(());
        }
        if expected.is_some_and(|v| v != row.version) {
            return Err(ShellError::VersionConflict);
        }
        repo::tombstone(&mut tx, row.id, cx.now()).await?;
        self.sync_mentions(&mut tx, cx, subject.id, row.id, "", &[])
            .await?;
        let payload = CommentEventV1 {
            id,
            parent_id: row.parent_id.map(CommentId::from_uuid),
            author_user_id: UserId::from_uuid(row.author_user_id),
            mentioned_user_ids: Vec::new(),
            reply_recipient_ids: Vec::new(),
            subject_recipient_ids: Vec::new(),
        };
        self.emit(&mut tx, COMMENT_DELETED, &subject, &payload, client_key)
            .await?;
        tx.commit().await.map_err(internal)?;
        Ok(())
    }

    /// The people the subject's module wants told of a new root comment, without the author and
    /// the mentioned.
    async fn subject_recipients(
        &self,
        cx: &Ctx,
        subject: &Subj,
        verdict: Option<&Verdict>,
        author: UserId,
        mentioned: &[UserId],
    ) -> Result<Vec<UserId>, ShellError> {
        let Some(policy) = self.policy_for(&subject.reference) else {
            return Ok(Vec::new());
        };
        let asked = verdict.filter(|v| v.subject == subject.id && v.reference == subject.reference);
        let mut users = match asked.and_then(|v| v.recipients.clone()) {
            Some(answer) => answer?,
            None => {
                let target = wrapt_shell_api::Target {
                    reference: subject.reference.clone(),
                    id: subject.id,
                };
                policy.recipients_of_new_comment(cx, &target).await?
            }
        };
        users.retain(|u| *u != author && !mentioned.contains(u));
        users.sort();
        users.dedup();
        Ok(users)
    }

    /// Closes or reopens a thread; see [`CommentService::resolve`].
    pub(crate) async fn resolve_comment(
        &self,
        cx: &Ctx,
        id: CommentId,
        resolved: bool,
        client_key: Option<&str>,
    ) -> Result<Comment, ShellError> {
        let principal = cx.principal();
        let verdict = self.comment_verdict(cx, id).await;
        let mut tx = self.begin(cx).await?;
        let row = repo::lock_readable(&mut tx, principal, id.as_uuid())
            .await?
            .ok_or(ShellError::NotFound)?;
        let subject = self.subject_of(&mut tx, principal, &row).await?;
        require_comment(principal, subject.id, &subject.acl)?;
        self.require_policy(cx, &subject, verdict.as_ref()).await?;
        crate::access::require_direct_write(principal, "comments")?;
        if row.deleted_at.is_some() {
            return Err(ShellError::NotFound);
        }
        if row.parent_id.is_some() {
            return Err(ShellError::Invalid(
                "only the first comment of a thread can be closed".to_owned(),
            ));
        }
        if row.resolved_at.is_some() == resolved {
            tx.rollback().await.map_err(internal)?;
            return row.into_comment();
        }
        let state = resolved.then(|| (cx.now(), cx.actor().user_id().as_uuid()));
        let updated = repo::set_resolved(&mut tx, row.id, state).await?;
        let payload = CommentEventV1 {
            id,
            parent_id: None,
            author_user_id: UserId::from_uuid(row.author_user_id),
            mentioned_user_ids: Vec::new(),
            reply_recipient_ids: Vec::new(),
            subject_recipient_ids: Vec::new(),
        };
        let event = if resolved {
            COMMENT_CLOSED
        } else {
            COMMENT_REOPENED
        };
        self.emit(&mut tx, event, &subject, &payload, client_key)
            .await?;
        tx.commit().await.map_err(internal)?;
        updated.into_comment()
    }

    /// Locks the subject of an already locked comment and reads its ACL.
    async fn subject_of(
        &self,
        tx: &mut Tx,
        principal: &Principal,
        row: &CommentRow,
    ) -> Result<Subj, ShellError> {
        let reference: Ref = row.subject_ref.parse().map_err(internal)?;
        self.lock_subject(tx, principal, row.subject_id, reference)
            .await
    }

    /// Edit: the author only. An agent edits only what its own thread or run wrote.
    fn may_edit(&self, cx: &Ctx, row: &CommentRow) -> bool {
        if row.author_user_id != cx.actor().user_id().as_uuid() {
            return false;
        }
        if !is_agent(cx) {
            return true;
        }
        let Some(mine) = agent_ref(cx) else {
            return false;
        };
        row.author_via
            .as_ref()
            .and_then(|v| serde_json::from_value::<Actor>(v.clone()).ok())
            .is_some_and(|actor| match actor {
                Actor::Agent { agent, .. } => agent.reference == mine,
                _ => false,
            })
    }
}

#[async_trait]
impl CommentService for Store {
    async fn list(
        &self,
        cx: &Ctx,
        subject: &Ref,
        cursor: Option<&str>,
        limit: u32,
    ) -> Result<CommentPage, ShellError> {
        self.list_comments(cx, subject, cursor, limit).await
    }

    async fn create(&self, cx: &Ctx, new: NewComment) -> Result<Comment, ShellError> {
        self.create_comment(cx, new, None).await
    }

    async fn edit(
        &self,
        cx: &Ctx,
        id: CommentId,
        body_md: String,
        expected_version: Option<Version>,
    ) -> Result<Comment, ShellError> {
        self.edit_comment(cx, id, body_md, expected_version, None)
            .await
    }

    async fn delete(&self, cx: &Ctx, id: CommentId) -> Result<(), ShellError> {
        self.delete_comment(cx, id, None, None).await
    }

    async fn resolve(
        &self,
        cx: &Ctx,
        id: CommentId,
        resolved: bool,
    ) -> Result<Comment, ShellError> {
        self.resolve_comment(cx, id, resolved, None).await
    }
}
