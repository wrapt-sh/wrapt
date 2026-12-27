//! The job `shell.deliver` (plan D4 step 2, D8): sends one item's immediate email. Before every
//! send, including the retry of frozen content, it re-checks the item, the recipient and the
//! preferences against the current state and stops rather than ever sending what is no longer
//! safe or changing content under the key.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind};
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_identity::User;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec};
use wrapt_mail_api::{EmailError, EmailMessage, Mailbox, single_line};
use wrapt_shell_api::{Channel, ShellError};

use super::local_time::{quiet_until, zone_of};
use super::repo::{self, Finish};
use super::schedule::{IMMEDIATE_CHANNEL, MAIL_QUEUE, immediate_key};
use super::send::{mail_key, send_and_record};
use super::templates::{ImmediateContent, ImmediateEmail, ItemLine, freeze_title};
use crate::delivery::channels_in;
use crate::inbox::{ITEM_COLUMNS, ItemRow, internal, push_visible};
use crate::prefs::{Preferences, preferences_for};
use crate::{LateDeps, ShellDeps};

/// The job kind.
pub const DELIVER_KIND: &str = "shell.deliver";

/// The `shell.deliver` kind and its handler.
#[must_use]
pub fn deliver_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DELIVER_KIND,
            queue: MAIL_QUEUE,
            max_attempts: 12,
            // Above SV4's largest attempt budget (30 s) plus database time.
            timeout: Duration::from_secs(120),
            critical: false,
        },
        Arc::new(Deliver { late }),
    )
}

struct Deliver {
    late: LateDeps,
}

#[derive(Deserialize)]
struct Args {
    item_id: Uuid,
    channel: String,
}

impl JobHandler for Deliver {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let Some(deps) = self.late.get() else {
                return Err(JobError::retryable("the shell is not wired yet"));
            };
            let args: Args = cx.args()?;
            if args.channel != IMMEDIATE_CHANNEL {
                return Err(JobError::invalid_args("unknown channel"));
            }
            attempt(deps, cx, args.item_id).await
        })
    }
}

pub(super) fn shell_error(error: ShellError) -> JobError {
    match error {
        ShellError::Unavailable(m) | ShellError::Internal(m) => JobError::retryable(m),
        other => JobError::permanent("deliver", other.to_string()),
    }
}

pub(super) fn identity_error(error: impl std::fmt::Display) -> JobError {
    tracing::error!(error = %error, "identity lookup failed");
    JobError::retryable("identity")
}

/// What the checks decided.
enum Verdict {
    /// Nothing may be sent; record this ending.
    End(Finish),
    /// Not now: quiet hours end after this long.
    Snooze(Duration),
    /// Send this.
    Send {
        generation: i64,
        content: Box<ImmediateContent>,
    },
}

/// What is read before the transaction opens: identity and preferences use pools of their own.
struct Recipient {
    principal: Principal,
    user: User,
    prefs: Preferences,
}

async fn attempt(deps: &ShellDeps, cx: &JobCtx, item_id: Uuid) -> Result<(), JobError> {
    let key = immediate_key(item_id);
    let now = cx.cx().now();
    // Peek at the row for the recipient, then look the recipient up before the locking
    // transaction opens.
    let mut peek = Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
        .await
        .map_err(|e| shell_error(internal(e)))?;
    let row = repo::get(&mut peek, &key)
        .await
        .map_err(|e| shell_error(internal(e)))?;
    peek.rollback()
        .await
        .map_err(|e| shell_error(internal(e)))?;
    let Some(row) = row else {
        tracing::warn!(key, "a delivery job without a delivery row");
        return Ok(());
    };
    if !row.is_pending() {
        return Ok(());
    }
    let user_id = UserId::from_uuid(row.user_id);
    let recipient = recipient(deps, user_id).await?;

    let mut tx = Tx::begin(cx.db(), crate::SCHEMA, cx.cx())
        .await
        .map_err(|e| shell_error(internal(e)))?;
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
    let verdict = check(
        deps,
        &mut tx,
        &row,
        user_id,
        item_id,
        recipient.as_ref(),
        now,
    )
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
        Verdict::Snooze(after) => {
            tx.rollback().await.map_err(|e| shell_error(internal(e)))?;
            Err(JobError::snooze(after))
        }
        Verdict::Send {
            generation,
            content,
        } => {
            if row.content.is_none() {
                let value =
                    serde_json::to_value(&*content).map_err(|e| shell_error(internal(e)))?;
                repo::store_content(&mut tx, &key, &value, None, now)
                    .await
                    .map_err(|e| shell_error(internal(e)))?;
                tx.commit().await.map_err(|e| shell_error(internal(e)))?;
            } else {
                tx.rollback().await.map_err(|e| shell_error(internal(e)))?;
            }
            let message = build(&content, &mail_key(&key, generation));
            send_and_record(deps, cx, DELIVER_KIND, &key, generation, message).await
        }
    }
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
    let Some(user_row) = deps.identity.user(user).await.map_err(identity_error)? else {
        return Ok(None);
    };
    let prefs = preferences_for(&deps.db, user).await.map_err(shell_error)?;
    Ok(Some(Recipient {
        principal,
        user: user_row,
        prefs,
    }))
}

fn build(content: &ImmediateContent, mail_key: &str) -> Result<EmailMessage, EmailError> {
    let to = Mailbox::new(&content.to_address, content.to_name.as_deref())?;
    EmailMessage::from_template(to, &ImmediateEmail::new(content), mail_key)
}

/// The data-class module of the item's subject, if the subject has a data class.
pub(crate) async fn data_class_module(
    deps: &ShellDeps,
    tx: &mut Tx,
    principal: &Principal,
    subject: Option<Uuid>,
) -> Result<Option<String>, ShellError> {
    let Some(subject) = subject else {
        return Ok(None);
    };
    let acl = deps
        .graph
        .entity_acl(tx, principal, &[subject])
        .await
        .map_err(internal)?;
    Ok(acl
        .get(&subject)
        .filter(|e| e.acl.data_class.is_some())
        .map(|e| e.module.clone()))
}

/// The checks of plan D4 step 2, in order, then D8's frozen-content checks, then quiet hours.
async fn check(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &repo::DeliveryRow,
    user_id: UserId,
    item_id: Uuid,
    recipient: Option<&Recipient>,
    now: Timestamp,
) -> Result<Verdict, ShellError> {
    let item: Option<ItemRow> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT {ITEM_COLUMNS} FROM shell.inbox_item i WHERE i.id = $1"
    )))
    .bind(item_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?;
    let Some(item) = item else {
        return Ok(Verdict::End(Finish::Skipped("gone")));
    };
    if item.state != "open" {
        return Ok(Verdict::End(Finish::Skipped("not_open")));
    }
    if item.seen_at.is_some() {
        return Ok(Verdict::End(Finish::Skipped("seen")));
    }
    let Some(recipient) = recipient else {
        return Ok(Verdict::End(Finish::Skipped("recipient_inactive")));
    };
    // The complete read rule, evaluated in the same statement as the item id (a subject the
    // recipient must read, and an overflow item with a readable folded occurrence).
    let mut qb = QueryBuilder::<Postgres>::new("SELECT i.id FROM shell.inbox_item i WHERE i.id = ");
    qb.push_bind(item_id);
    qb.push(" AND ");
    push_visible(&mut qb, &recipient.principal)?;
    let visible: Option<(Uuid,)> = qb
        .build_query_as()
        .fetch_optional(&mut **tx)
        .await
        .map_err(internal)?;
    if visible.is_none() {
        return Ok(Verdict::End(Finish::Skipped("not_readable")));
    }
    let channels = match channels_in(tx, &deps.registry, user_id, &item.type_id).await {
        Ok(channels) => channels,
        Err(ShellError::UnknownType(_)) => return Ok(Verdict::End(Finish::Skipped("channel_off"))),
        Err(other) => return Err(other),
    };
    if !channels.contains(&Channel::EmailImmediate) {
        return Ok(Verdict::End(Finish::Skipped("channel_off")));
    }
    let class = item.class()?;
    let module = data_class_module(deps, tx, &recipient.principal, item.subject_id).await?;
    let frozen: Option<ImmediateContent> = match &row.content {
        Some(value) => match serde_json::from_value(value.clone()) {
            Ok(content) => Some(content),
            Err(_) => {
                tracing::error!(item = %item_id, "a frozen delivery does not decode");
                return Ok(Verdict::End(Finish::Failed("content_changed")));
            }
        },
        None => None,
    };
    if let Some(frozen) = &frozen {
        if frozen.to_address != recipient.user.email {
            return Ok(Verdict::End(Finish::Skipped("address_changed")));
        }
        if !frozen.item.redacted && module.is_some() {
            return Ok(Verdict::End(Finish::Skipped("redaction_changed")));
        }
    }
    // Quiet hours last: a snooze freezes nothing and uses no attempt.
    if let Some(quiet) = &recipient.prefs.quiet_hours {
        let zone = zone_of(
            recipient.prefs.time_zone.as_deref(),
            &recipient.user.timezone,
        );
        if let Some(until) = quiet_until(now, &zone, quiet) {
            let wait = until.as_jiff().duration_since(now.as_jiff());
            let wait = Duration::try_from(wait).unwrap_or(Duration::from_secs(1));
            return Ok(Verdict::Snooze(wait));
        }
    }
    let content = match frozen {
        Some(content) => content,
        None => {
            let (title, redacted) = freeze_title(&item.title, class, module.as_deref());
            ImmediateContent {
                to_address: recipient.user.email.clone(),
                to_name: Some(single_line(&recipient.user.display_name, 100))
                    .filter(|n| !n.is_empty()),
                origin: deps.app_origin.clone(),
                item: ItemLine {
                    item_id,
                    subject_id: item.subject_id,
                    type_id: item.type_id.clone(),
                    title,
                    reference: item.subject_ref.clone(),
                    redacted,
                },
            }
        }
    };
    Ok(Verdict::Send {
        generation: row.mail_generation,
        content: Box::new(content),
    })
}
