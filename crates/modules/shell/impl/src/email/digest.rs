//! The digest (plan D5, D8): `shell.digest_sweep` finds, every minute, the people whose digest
//! is due and records one pending delivery per person and local date; `shell.digest` composes
//! the email under the recipient's own read rule, freezes it, re-checks every contributing item
//! before every send, and sends it.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_db::Tx;
use wrapt_identity::User;
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};
use wrapt_mail_api::{EmailError, EmailMessage, Mailbox, single_line};
use wrapt_shell_api::{Channel, InboxClass, ShellError};

use super::deliver::{identity_error, shell_error};
use super::local_time::{digest_due, zone_of};
use super::repo::{self, Finish};
use super::schedule::MAIL_QUEUE;
use super::send::{mail_key, send_and_record};
use super::templates::{
    DIGEST_CONTENT_BUDGET, DigestContent, DigestEmail, ItemLine, fit_digest, freeze_title,
};
use crate::delivery::channels_in;
use crate::inbox::{DigestRow, Tab, digest_rows, internal, push_visible};
use crate::prefs::{DigestPrefs, digest_prefs_of};
use crate::{LateDeps, ShellDeps};

/// The digest job's kind.
pub const DIGEST_KIND: &str = "shell.digest";
/// The sweep's kind (also its schedule's name).
pub const DIGEST_SWEEP_KIND: &str = "shell.digest_sweep";

const SWEEP_QUEUE: &str = "maintenance";
const DIGEST_CHANNEL: &str = "email_digest";

/// Rows read per section; counting stops here ("+980 or more").
const CAP: i64 = 1000;
/// Rows listed per section.
const LISTED: usize = 20;

/// The idempotency key of a person's digest for a local date (also the delivery key and the
/// job's `unique_key`).
pub(crate) fn digest_key(user: Uuid, date: &str) -> String {
    format!("shell.digest:{user}:{date}")
}

/// The `shell.digest_sweep` kind and its handler.
#[must_use]
pub fn digest_sweep_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIGEST_SWEEP_KIND,
            queue: SWEEP_QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Sweep { late }),
    )
}

/// Every minute, UTC; a missed fire is skipped (the next sweep catches the day up) and a running
/// sweep is not doubled.
#[must_use]
pub fn digest_sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIGEST_SWEEP_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: DIGEST_SWEEP_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// The `shell.digest` kind and its handler.
#[must_use]
pub fn digest_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIGEST_KIND,
            queue: MAIL_QUEUE,
            max_attempts: 12,
            // Above SV4's largest attempt budget (30 s) plus database time.
            timeout: Duration::from_secs(120),
            critical: false,
        },
        Arc::new(Digest { late }),
    )
}

// ------------------------------------------------------------------------------------- sweep

struct Sweep {
    late: LateDeps,
}

impl JobHandler for Sweep {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(JobError::retryable("the shell is not wired yet"));
            };
            sweep(deps, cx).await
        })
    }
}

async fn begin(cx: &JobCtx) -> Result<Tx, JobError> {
    Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
        .await
        .map_err(|e| shell_error(internal(e)))
}

/// People with an open item in a digest section: needs-action classes open, or mention classes
/// open and unseen. No elapsed-time filter: only the per-date key suppresses (plan M2).
const CANDIDATES: &str = "SELECT DISTINCT recipient_id FROM shell.inbox_item WHERE state = 'open' \
    AND (class IN ('review_request', 'action_item', 'decision_due', 'alert') \
    OR (class IN ('assignment', 'mention') AND seen_at IS NULL))";

async fn sweep(deps: &ShellDeps, cx: &JobCtx) -> Result<(), JobError> {
    let now = cx.cx().now();
    let mut tx = begin(cx).await?;
    let candidates: Vec<Uuid> = sqlx::query_scalar(CANDIDATES)
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| shell_error(internal(e)))?;
    let prefs = digest_prefs_of(&mut tx, &candidates)
        .await
        .map_err(shell_error)?;
    tx.rollback().await.map_err(|e| shell_error(internal(e)))?;

    // (user, local date, key) of everyone due now.
    let mut due: Vec<(Uuid, String, String)> = Vec::new();
    for candidate in candidates {
        let user_id = UserId::from_uuid(candidate);
        let Some(user) = deps.identity.user(user_id).await.map_err(identity_error)? else {
            continue;
        };
        let prefs = prefs
            .get(&candidate)
            .cloned()
            .unwrap_or_else(DigestPrefs::default);
        let zone = zone_of(prefs.time_zone.as_deref(), &user.timezone);
        let Some(date) = digest_due(now, &zone, &prefs.working_days, &prefs.digest_time) else {
            continue;
        };
        let active = deps
            .identity
            .principal_for(user_id, PrincipalKind::Session)
            .await
            .map_err(identity_error)?;
        if active.is_none() {
            continue;
        }
        let date = date.to_string();
        let key = digest_key(candidate, &date);
        due.push((candidate, date, key));
    }
    if due.is_empty() {
        return Ok(());
    }
    let keys: Vec<String> = due.iter().map(|(_, _, key)| key.clone()).collect();
    let mut tx = begin(cx).await?;
    let known: Vec<String> =
        sqlx::query_scalar("SELECT key FROM shell.delivery WHERE key = ANY($1)")
            .bind(keys)
            .fetch_all(&mut *tx)
            .await
            .map_err(|e| shell_error(internal(e)))?;
    tx.rollback().await.map_err(|e| shell_error(internal(e)))?;
    let known: HashSet<String> = known.into_iter().collect();

    for (user, date, key) in due.into_iter().filter(|(_, _, key)| !known.contains(key)) {
        let Some(jobs) = deps.jobs.get() else {
            return Err(JobError::retryable("the jobs handle is not bound"));
        };
        let mut tx = begin(cx).await?;
        let inserted = repo::insert_pending(
            &mut tx,
            UserId::from_uuid(user),
            DIGEST_CHANNEL,
            &key,
            &[],
            now,
        )
        .await
        .map_err(|e| shell_error(internal(e)))?;
        if inserted {
            let draft = JobDraft::new(
                DIGEST_KIND,
                &json!({"user_id": user.to_string(), "date": date}),
            )
            .unique_key(&key);
            jobs.enqueue(&mut tx, draft)
                .await
                .map_err(|e| shell_error(internal(e)))?;
        }
        tx.commit().await.map_err(|e| shell_error(internal(e)))?;
    }
    Ok(())
}

// ------------------------------------------------------------------------------------ digest

struct Digest {
    late: LateDeps,
}

#[derive(Deserialize)]
struct Args {
    user_id: Uuid,
    date: String,
}

impl JobHandler for Digest {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(JobError::retryable("the shell is not wired yet"));
            };
            let args: Args = cx.args()?;
            attempt(deps, cx, &args).await
        })
    }
}

/// What the checks decided.
enum Verdict {
    /// Nothing may be sent; record this ending.
    End(Finish),
    /// Send this. `first` carries the ids to store with the content when it was just composed.
    Send {
        generation: i64,
        content: Box<DigestContent>,
        first: Option<Vec<Uuid>>,
    },
}

struct Recipient {
    principal: Principal,
    user: User,
}

async fn recipient(deps: &ShellDeps, user: UserId) -> Result<Option<Recipient>, JobError> {
    let Some(principal) = deps
        .identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .map_err(identity_error)?
    else {
        return Ok(None);
    };
    let Some(user) = deps.identity.user(user).await.map_err(identity_error)? else {
        return Ok(None);
    };
    Ok(Some(Recipient { principal, user }))
}

async fn attempt(deps: &ShellDeps, cx: &JobCtx, args: &Args) -> Result<(), JobError> {
    let key = digest_key(args.user_id, &args.date);
    let now = cx.cx().now();
    let mut peek = begin(cx).await?;
    let row = repo::get(&mut peek, &key)
        .await
        .map_err(|e| shell_error(internal(e)))?;
    peek.rollback()
        .await
        .map_err(|e| shell_error(internal(e)))?;
    let Some(row) = row else {
        tracing::warn!(key, "a digest job without a delivery row");
        return Ok(());
    };
    if !row.is_pending() {
        return Ok(());
    }
    let user_id = UserId::from_uuid(row.user_id);
    let recipient = recipient(deps, user_id).await?;

    let mut tx = begin(cx).await?;
    let Some(row) = repo::lock(&mut tx, &key)
        .await
        .map_err(|e| shell_error(internal(e)))?
    else {
        return Ok(());
    };
    if !row.is_pending() {
        tx.rollback().await.map_err(|e| shell_error(internal(e)))?;
        return Ok(());
    }
    let verdict = check(deps, &mut tx, &row, user_id, recipient.as_ref())
        .await
        .map_err(shell_error)?;
    match verdict {
        Verdict::End(finish) => {
            repo::finish(&mut tx, &key, &finish, now)
                .await
                .map_err(|e| shell_error(internal(e)))?;
            tx.commit().await.map_err(|e| shell_error(internal(e)))?;
            Ok(())
        }
        Verdict::Send {
            generation,
            content,
            first,
        } => {
            if let Some(ids) = first {
                let value =
                    serde_json::to_value(&*content).map_err(|e| shell_error(internal(e)))?;
                repo::store_content(&mut tx, &key, &value, Some(&ids), now)
                    .await
                    .map_err(|e| shell_error(internal(e)))?;
                tx.commit().await.map_err(|e| shell_error(internal(e)))?;
            } else {
                tx.rollback().await.map_err(|e| shell_error(internal(e)))?;
            }
            let message = build(&content, &mail_key(&key, generation));
            send_and_record(deps, cx, DIGEST_KIND, &key, generation, message).await
        }
    }
}

fn build(content: &DigestContent, mail_key: &str) -> Result<EmailMessage, EmailError> {
    let to = Mailbox::new(&content.to_address, content.to_name.as_deref())?;
    EmailMessage::from_template(to, &DigestEmail::new(content), mail_key)
}

async fn check(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &repo::DeliveryRow,
    user_id: UserId,
    recipient: Option<&Recipient>,
) -> Result<Verdict, ShellError> {
    let Some(recipient) = recipient else {
        return Ok(Verdict::End(Finish::Skipped("recipient_inactive")));
    };
    let Some(value) = &row.content else {
        return compose(deps, tx, user_id, recipient, row.mail_generation).await;
    };
    let frozen: DigestContent = match serde_json::from_value(value.clone()) {
        Ok(content) => content,
        Err(_) => {
            tracing::error!("a frozen digest does not decode");
            return Ok(Verdict::End(Finish::Failed("content_changed")));
        }
    };
    if let Some(reason) = recheck(deps, tx, row, user_id, recipient, &frozen).await? {
        return Ok(Verdict::End(Finish::Skipped(reason)));
    }
    Ok(Verdict::Send {
        generation: row.mail_generation,
        content: Box::new(frozen),
        first: None,
    })
}

/// D8's checks before a retry sends frozen content, in the plan's order. `Some(reason)` stops it.
async fn recheck(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &repo::DeliveryRow,
    user_id: UserId,
    recipient: &Recipient,
    frozen: &DigestContent,
) -> Result<Option<&'static str>, ShellError> {
    if frozen.to_address != recipient.user.email {
        return Ok(Some("address_changed"));
    }
    let ids = &row.item_ids;
    let existing: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE id = ANY($1)")
            .bind(ids.clone())
            .fetch_one(&mut **tx)
            .await
            .map_err(internal)?;
    if usize::try_from(existing).ok() != Some(ids.len()) {
        return Ok(Some("gone"));
    }
    let mut qb =
        QueryBuilder::<Postgres>::new("SELECT count(*) FROM shell.inbox_item i WHERE i.id = ANY(");
    qb.push_bind(ids.clone());
    qb.push(") AND ");
    push_visible(&mut qb, &recipient.principal)?;
    let visible: i64 = qb
        .build_query_scalar()
        .fetch_one(&mut **tx)
        .await
        .map_err(internal)?;
    if usize::try_from(visible).ok() != Some(ids.len()) {
        return Ok(Some("not_readable"));
    }
    let types: Vec<String> =
        sqlx::query_scalar("SELECT DISTINCT type_id FROM shell.inbox_item WHERE id = ANY($1)")
            .bind(ids.clone())
            .fetch_all(&mut **tx)
            .await
            .map_err(internal)?;
    for type_id in &types {
        match channels_in(tx, &deps.registry, user_id, type_id).await {
            Ok(channels) if channels.contains(&Channel::EmailDigest) => {}
            Ok(_) | Err(ShellError::UnknownType(_)) => return Ok(Some("channel_off")),
            Err(other) => return Err(other),
        }
    }
    // The items' CURRENT subjects: a merge moves an item to the survivor, whose data class
    // decides, not the frozen loser's id.
    let unredacted_items: Vec<Uuid> = frozen
        .needs_action
        .iter()
        .chain(&frozen.mentions)
        .filter(|line| !line.redacted)
        .map(|line| line.item_id)
        .collect();
    let unredacted: Vec<Uuid> = sqlx::query_scalar(
        "SELECT DISTINCT subject_id FROM shell.inbox_item \
         WHERE id = ANY($1) AND subject_id IS NOT NULL",
    )
    .bind(unredacted_items)
    .fetch_all(&mut **tx)
    .await
    .map_err(internal)?;
    let classed = data_class_modules(deps, tx, &recipient.principal, &unredacted).await?;
    if !classed.is_empty() {
        return Ok(Some("redaction_changed"));
    }
    Ok(None)
}

/// Subject id to module, for the subjects among `ids` that have a data class.
async fn data_class_modules(
    deps: &ShellDeps,
    tx: &mut Tx,
    principal: &Principal,
    ids: &[Uuid],
) -> Result<std::collections::HashMap<Uuid, String>, ShellError> {
    if ids.is_empty() {
        return Ok(std::collections::HashMap::new());
    }
    let acl = deps
        .graph
        .entity_acl(tx, principal, ids)
        .await
        .map_err(internal)?;
    Ok(acl
        .into_iter()
        .filter(|(_, e)| e.acl.data_class.is_some())
        .map(|(id, e)| (id, e.module))
        .collect())
}

/// Composes the digest for the first attempt (plan D5), under the recipient's own read rule.
async fn compose(
    deps: &ShellDeps,
    tx: &mut Tx,
    user_id: UserId,
    recipient: &Recipient,
    generation: i64,
) -> Result<Verdict, ShellError> {
    // An allowlist: only registered types that reach the digest for this person. Items of a
    // type this build does not know are never listed, whatever the preferences say.
    let mut allowed = Vec::new();
    for spec in deps.registry.specs() {
        if channels_in(tx, &deps.registry, user_id, spec.id)
            .await?
            .contains(&Channel::EmailDigest)
        {
            allowed.push(spec.id.to_owned());
        }
    }
    if allowed.is_empty() {
        return Ok(Verdict::End(Finish::Skipped("empty")));
    }
    let needs = digest_rows(
        tx,
        &recipient.principal,
        Tab::NeedsAction,
        false,
        &allowed,
        CAP,
    )
    .await?;
    let mentions =
        digest_rows(tx, &recipient.principal, Tab::Mentions, true, &allowed, CAP).await?;
    if needs.is_empty() && mentions.is_empty() {
        return Ok(Verdict::End(Finish::Skipped("empty")));
    }
    let listed_subjects: Vec<Uuid> = needs
        .iter()
        .take(LISTED)
        .chain(mentions.iter().take(LISTED))
        .filter_map(|r| r.subject_id)
        .collect();
    let classed = data_class_modules(deps, tx, &recipient.principal, &listed_subjects).await?;
    let lines = |rows: &[DigestRow]| -> Result<Vec<ItemLine>, ShellError> {
        rows.iter()
            .take(LISTED)
            .map(|r| {
                let class: InboxClass = r.class.parse().map_err(internal)?;
                let module = r
                    .subject_id
                    .and_then(|s| classed.get(&s))
                    .map(String::as_str);
                let (title, redacted) = freeze_title(&r.title, class, module);
                Ok(ItemLine {
                    item_id: r.id,
                    subject_id: r.subject_id,
                    type_id: r.type_id.clone(),
                    title,
                    reference: r.subject_ref.clone(),
                    redacted,
                })
            })
            .collect()
    };
    let more =
        |rows: &[DigestRow]| u32::try_from(rows.len().saturating_sub(LISTED)).unwrap_or(u32::MAX);
    let cap = usize::try_from(CAP).unwrap_or(usize::MAX);
    let mut content = DigestContent {
        to_address: recipient.user.email.clone(),
        to_name: Some(single_line(&recipient.user.display_name, 100)).filter(|n| !n.is_empty()),
        origin: deps.app_origin.clone(),
        needs_action: lines(&needs)?,
        needs_action_more: more(&needs),
        needs_action_capped: needs.len() >= cap,
        mentions: lines(&mentions)?,
        mentions_more: more(&mentions),
        mentions_capped: mentions.len() >= cap,
    };
    fit_digest(&mut content, DIGEST_CONTENT_BUDGET);
    // Every contributing item: listed, counted, and rows fitting moved into "more".
    let ids: Vec<Uuid> = needs.iter().chain(&mentions).map(|r| r.id).collect();
    Ok(Verdict::Send {
        generation,
        content: Box::new(content),
        first: Some(ids),
    })
}
