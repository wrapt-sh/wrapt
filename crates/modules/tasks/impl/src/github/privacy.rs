//! Personal data held by code links (plan D2; C15, ADR-0019): helpers of
//! [`TasksPrivacy`](crate::TasksPrivacy).
//!
//! A pull request's `author_login` identifies a person, and the `tasks.github` setting's
//! `people` map ties a login to a Wrapt handle. For a subject:
//!
//! - [`logins`] finds the subject's logins, the union of two sources: the mapped logins (those
//!   whose handle is one of the subject's handles or the current handle of one of the
//!   subject's users; the identity handler may have pseudonymized the handle already, so the
//!   resolved handles come first) and the logins the subject's users connected themselves
//!   through the `github_user` provider (`GithubApi::logins_of`, OB3);
//! - [`count`] and [`export`] read the code links of those logins; the export leaves out the
//!   link's `title`, `branch` and `url` (task content, which follows the task's own retention
//!   and erasure) and carries the task's ACL;
//! - [`erase`] sets `author_login` to null on those links, inside the caller's transaction;
//! - [`forget_people`] then removes those logins from the setting. Call it **after** the
//!   transaction of [`erase`] has committed: the mapping is the lookup a retry needs, so it must
//!   outlive a rolled-back erasure. Both steps are idempotent, and a crash between them is
//!   repaired by running them again. A later webhook for the same pull request would write the
//!   login again, but it is unmapped by then and no longer resolves to the subject.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, id::UserId};
use wrapt_db::Tx;
use wrapt_identity::{Identity, IdentityError};
use wrapt_integrations_api::{IntegrationsError, domain::GithubApi};
use wrapt_privacy_api::SubjectIdentifiers;
use wrapt_settings::{SettingPatch, Settings, SettingsError};

use super::settings::{GITHUB, GithubSettings};

/// Why a code link privacy step failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LinkPrivacyError {
    /// The database failed.
    #[error("the code link store failed")]
    Database(#[from] sqlx::Error),
    /// The user lookup failed.
    #[error("the user lookup failed")]
    Identity(#[from] IdentityError),
    /// The connected logins could not be read.
    #[error("the connected GitHub logins could not be read")]
    Connections(#[from] IntegrationsError),
    /// The setting could not be written.
    #[error("the tasks.github setting could not be written")]
    Settings(#[from] SettingsError),
}

/// A code link in an export, with the task whose ACL it carries.
#[derive(Debug, Clone)]
pub(crate) struct ExportedLink {
    /// The identifiers and dates, no task content.
    pub data: Value,
    /// The task (and graph entity) the link belongs to; the caller reads its ACL from the graph.
    pub task_id: Uuid,
}

/// The logins of the subject: the `people` map's and the connected ones, de-duplicated
/// without regard to case.
///
/// **Limit (ordering).** The connection can be gone: a person who disconnected earlier has none,
/// and the integrations handler deletes it when the person is erased. The privacy fan-out runs
/// every phase 1 handler (Tasks and integrations both) as an independent queued job with no
/// order between them, and phase 2 (where the events handler scrubs the outbox that
/// integrations' disconnect writes to) cannot host integrations. So Tasks guarantees only this:
/// it finds the connected login if the connection still exists when its job runs, and the
/// `people` map logins always; if integrations erased first, a login known only through the
/// connection is no longer resolvable and its links keep `author_login`. A failing connection
/// read is an error (never a silent miss), so that erase is retried.
pub(crate) async fn logins(
    settings: &GithubSettings,
    identity: &Identity,
    github: &dyn GithubApi,
    cx: &Ctx,
    s: &SubjectIdentifiers,
) -> Result<Vec<String>, LinkPrivacyError> {
    let mut handles: Vec<String> = s.handles.iter().map(|h| h.to_ascii_lowercase()).collect();
    for id in &s.user_ids {
        if let Some(user) = identity.user(UserId::from_uuid(*id)).await? {
            handles.push(user.handle.to_ascii_lowercase());
        }
    }
    let mut out: Vec<String> = settings
        .people
        .iter()
        .filter(|(_, mapped)| handles.contains(&mapped.to_ascii_lowercase()))
        .map(|(login, _)| login.clone())
        .collect();
    if !s.user_ids.is_empty() {
        out.extend(github.logins_of(cx, &s.user_ids).await?);
    }
    out.sort_by_key(|l| l.to_ascii_lowercase());
    out.dedup_by_key(|l| l.to_ascii_lowercase());
    Ok(out)
}

fn lowered(logins: &[String]) -> Vec<String> {
    logins.iter().map(|l| l.to_ascii_lowercase()).collect()
}

/// How many code links have an author among `logins`.
pub(crate) async fn count(tx: &mut Tx, logins: &[String]) -> Result<i64, LinkPrivacyError> {
    if logins.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query_scalar(
        "SELECT count(*) FROM tasks.code_link WHERE lower(author_login) = ANY($1)",
    )
    .bind(lowered(logins))
    .fetch_one(&mut **tx)
    .await?)
}

/// The content-free rows of the links whose author is among `logins`.
pub(crate) async fn export(
    tx: &mut Tx,
    logins: &[String],
) -> Result<Vec<ExportedLink>, LinkPrivacyError> {
    if logins.is_empty() {
        return Ok(Vec::new());
    }
    let rows = sqlx::query(
        "SELECT c.id, t.number AS task_number, c.repo_full_name, c.kind, c.number, \
         c.author_login, c.created_at::text AS created_at, c.updated_at::text AS updated_at, \
         c.task_id \
         FROM tasks.code_link c JOIN tasks.task t ON t.id = c.task_id \
         WHERE lower(c.author_login) = ANY($1) ORDER BY c.created_at, c.id",
    )
    .bind(lowered(logins))
    .fetch_all(&mut **tx)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(ExportedLink {
                data: json!({
                    "link_id": r.try_get::<Uuid, _>("id")?,
                    "task_key": format!("{}-{}", crate::PREFIX, r.try_get::<i64, _>("task_number")?),
                    "repo_full_name": r.try_get::<String, _>("repo_full_name")?,
                    "kind": r.try_get::<String, _>("kind")?,
                    "number": r.try_get::<Option<i32>, _>("number")?,
                    "author_login": r.try_get::<Option<String>, _>("author_login")?,
                    "created_at": r.try_get::<String, _>("created_at")?,
                    "updated_at": r.try_get::<String, _>("updated_at")?,
                }),
                task_id: r.try_get("task_id")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()
        .map_err(LinkPrivacyError::from)
}

/// Nulls `author_login` on the links of `logins`, in `tx`, and returns how many it changed. It
/// does not touch the setting, so a rollback of `tx` leaves everything as it was and a retry
/// finds the same logins. Commit `tx`, then call [`forget_people`] (C15: the caller commits,
/// then forgets).
pub(crate) async fn erase(tx: &mut Tx, logins: &[String]) -> Result<u64, LinkPrivacyError> {
    if logins.is_empty() {
        return Ok(0);
    }
    Ok(sqlx::query(
        "UPDATE tasks.code_link SET author_login = NULL WHERE lower(author_login) = ANY($1)",
    )
    .bind(lowered(logins))
    .execute(&mut **tx)
    .await?
    .rows_affected())
}

/// Removes `logins` from the `tasks.github` setting's `people` map. **Call it after the
/// transaction of [`erase`] has committed**; it commits at once, in its own transaction, and is
/// safe to repeat. `cx` must be an administrator or the system principal (the setting is
/// admin-only).
pub(crate) async fn forget_people(
    cx: &Ctx,
    settings_service: &Settings,
    logins: &[String],
) -> Result<(), LinkPrivacyError> {
    if logins.is_empty() {
        return Ok(());
    }
    // RFC 7396: null removes the entry.
    let removal: serde_json::Map<String, Value> = logins
        .iter()
        .map(|login| (login.clone(), Value::Null))
        .collect();
    settings_service
        .update(
            cx,
            GITHUB.name(),
            SettingPatch::Merge(json!({ "people": removal })),
            None,
        )
        .await?;
    Ok(())
}
