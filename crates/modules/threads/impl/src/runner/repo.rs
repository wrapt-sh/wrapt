//! The `threads.runner_profile` rows.

use serde_json::Value;
use sqlx::Row;
use sqlx::postgres::PgRow;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_db::Tx;
use wrapt_threads_api::{AllowedFor, ThreadsError};

use crate::ThreadsDeps;
use crate::service::{Failure, unavailable};

/// One profile.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ProfileRow {
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) config: Value,
    pub(crate) secret_refs: Value,
    pub(crate) capabilities: Value,
    pub(crate) backend_identity: Option<String>,
    pub(crate) enabled: bool,
    pub(crate) implicit: bool,
    pub(crate) allowed_for: AllowedFor,
    pub(crate) cross_thread: String,
    pub(crate) acknowledgement_missing: bool,
    pub(crate) acknowledged_at: Option<Timestamp>,
    pub(crate) acknowledged_by: Option<Uuid>,
    pub(crate) version: i64,
    pub(crate) updated_at: Timestamp,
    pub(crate) updated_by: Option<Uuid>,
    /// Set while an administrator drains the runner (OV4e).
    pub(crate) draining_since: Option<Timestamp>,
    /// Set when the runner was unpaired (OV4e).
    pub(crate) retired_at: Option<Timestamp>,
    /// The accounts to sign out after an unpair, by name (OV4e).
    pub(crate) retired_accounts: Vec<String>,
    /// When those accounts were signed out (OV4e).
    pub(crate) accounts_signed_out_at: Option<Timestamp>,
}

const COLUMNS: &str = "name, kind, config, secret_refs, capabilities, backend_identity, enabled, \
    implicit, allowed_for, cross_thread, acknowledgement_missing, acknowledged_at, acknowledged_by, \
    version, updated_at, updated_by, draining_since, retired_at, retired_accounts, \
    accounts_signed_out_at";

impl ProfileRow {
    fn from_row(r: &PgRow) -> Result<Self, Failure> {
        let allowed: Value = r.try_get("allowed_for")?;
        Ok(Self {
            name: r.try_get("name")?,
            kind: r.try_get("kind")?,
            config: r.try_get("config")?,
            secret_refs: r.try_get("secret_refs")?,
            capabilities: r.try_get("capabilities")?,
            backend_identity: r.try_get("backend_identity")?,
            enabled: r.try_get("enabled")?,
            implicit: r.try_get("implicit")?,
            allowed_for: serde_json::from_value(allowed).map_err(unavailable)?,
            cross_thread: r.try_get("cross_thread")?,
            acknowledgement_missing: r.try_get("acknowledgement_missing")?,
            acknowledged_at: r.try_get("acknowledged_at")?,
            acknowledged_by: r.try_get("acknowledged_by")?,
            version: r.try_get("version")?,
            updated_at: r.try_get("updated_at")?,
            updated_by: r.try_get("updated_by")?,
            draining_since: r.try_get("draining_since")?,
            retired_at: r.try_get("retired_at")?,
            retired_accounts: r.try_get("retired_accounts")?,
            accounts_signed_out_at: r.try_get("accounts_signed_out_at")?,
        })
    }

    /// Whether a new thread may choose this runner (OV4e, plan D5): enabled, not draining and
    /// not retired. Threads already pinned to it are not asked.
    #[must_use]
    pub(crate) fn open(&self) -> bool {
        self.enabled && self.draining_since.is_none() && self.retired_at.is_none()
    }

    /// An unpaired profile whose accounts were not all signed out yet.
    #[must_use]
    pub(crate) fn signout_pending(&self) -> bool {
        self.retired_at.is_some()
            && !self.retired_accounts.is_empty()
            && self.accounts_signed_out_at.is_none()
    }

    /// Whether the profile may be enabled now: a `shared` profile on an instance
    /// with more than one human member needs an acknowledgement. The one place the invariant
    /// is decided; announce, create, update and enable all call it.
    #[must_use]
    pub(crate) fn enable_allowed(&self, member_count: u64) -> bool {
        self.cross_thread != "shared" || member_count <= 1 || self.acknowledged_at.is_some()
    }
}

/// The profile `name`, locked when `lock`.
pub(crate) async fn get(
    tx: &mut Tx,
    name: &str,
    lock: bool,
) -> Result<Option<ProfileRow>, Failure> {
    let q = format!(
        "SELECT {COLUMNS} FROM threads.runner_profile WHERE name = $1{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    let row = sqlx::query(sqlx::AssertSqlSafe(q))
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
    row.as_ref().map(ProfileRow::from_row).transpose()
}

/// Every profile, by name.
pub(crate) async fn list(tx: &mut Tx) -> Result<Vec<ProfileRow>, Failure> {
    let q = format!("SELECT {COLUMNS} FROM threads.runner_profile ORDER BY name");
    let rows = sqlx::query(sqlx::AssertSqlSafe(q))
        .fetch_all(&mut **tx)
        .await?;
    rows.iter().map(ProfileRow::from_row).collect()
}

/// Whether any sandbox is pinned to the profile (so its backend identity is fixed).
pub(crate) async fn referenced(tx: &mut Tx, name: &str) -> Result<bool, Failure> {
    Ok(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM threads.sandbox WHERE runner = $1)")
            .bind(name)
            .fetch_one(&mut **tx)
            .await?,
    )
}

/// What an explicit profile is created from (the admin API's draft).
#[derive(Debug, Clone)]
pub struct Draft {
    pub name: String,
    pub kind: String,
    pub config: Value,
    pub secret_refs: Value,
    pub capabilities: Value,
    /// The identity the admin's config points at, when known.
    pub backend_identity: Option<String>,
    pub allowed_for: AllowedFor,
    pub cross_thread: String,
    pub enabled: bool,
    pub by: Option<Uuid>,
    /// The one-time token of a cloud server whose name this profile takes: the claim of that
    /// token is the one path that may create a profile with a name the server row reserves.
    pub server_token: Option<Uuid>,
}

/// Creates an explicit profile. A row of the same name replaces only an implicit one, and only
/// when the draft's backend identity equals the recorded one (an unknown side matches), or no
/// sandbox references the profile (review B4, ADR-0117 section 5). The replaced row's recorded
/// identity is kept when the draft names none.
///
/// # Errors
/// `Conflict` for an existing explicit profile, `RunnerIdentityChanged` for a replacement that
/// would change the identity of a referenced profile.
pub(crate) async fn create_explicit(
    tx: &mut Tx,
    draft: &Draft,
    now: Timestamp,
) -> Result<ProfileRow, Failure> {
    // The name lock every path that makes a profile takes, so a server's reservation of the name
    // cannot be taken between the check and the insert (OV4d).
    super::binding::lock_name(tx, &draft.name).await?;
    if super::cloud::repo::reserved(tx, &draft.name, draft.server_token).await? {
        return Err(ThreadsError::Conflict(
            "A runner profile or a server with this name exists.".to_owned(),
        )
        .into());
    }
    let existing = get(tx, &draft.name, true).await?;
    let mut identity = draft.backend_identity.clone();
    if let Some(old) = &existing {
        if !old.implicit {
            return Err(ThreadsError::Conflict(
                "A runner profile with this name exists.".to_owned(),
            )
            .into());
        }
        let differs = matches!((&old.backend_identity, &identity), (Some(a), Some(b)) if a != b)
            || old.kind != draft.kind && old.kind != "unannounced";
        if differs && referenced(tx, &draft.name).await? {
            return Err(ThreadsError::RunnerIdentityChanged.into());
        }
        if identity.is_none() {
            identity.clone_from(&old.backend_identity);
        }
        sqlx::query("DELETE FROM threads.runner_profile WHERE name = $1")
            .bind(&draft.name)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO threads.runner_profile
            (name, kind, config, secret_refs, capabilities, backend_identity, enabled, implicit,
             allowed_for, cross_thread, created_at, updated_at, updated_by)
         VALUES ($1, $2, $3, $4, $5, $6, $7, false, $8, $9, $10, $10, $11)",
    )
    .bind(&draft.name)
    .bind(&draft.kind)
    .bind(&draft.config)
    .bind(&draft.secret_refs)
    .bind(&draft.capabilities)
    .bind(&identity)
    .bind(draft.enabled)
    .bind(serde_json::to_value(&draft.allowed_for).map_err(unavailable)?)
    .bind(&draft.cross_thread)
    .bind(now)
    .bind(draft.by)
    .execute(&mut **tx)
    .await?;
    get(tx, &draft.name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile").into())
}

/// Changes a profile's config while no identity-determining key moves on a referenced profile.
/// Bumps the version.
///
/// # Errors
/// `NotFound`, `RunnerIdentityChanged`.
pub(crate) async fn patch_config(
    tx: &mut Tx,
    name: &str,
    config: &Value,
    now: Timestamp,
    by: Option<Uuid>,
) -> Result<ProfileRow, Failure> {
    let row = get(tx, name, true).await?.ok_or(ThreadsError::NotFound)?;
    if super::schema::runtime_moved(&row.kind, &row.config, config) {
        return Err(ThreadsError::RunnerIdentityChanged.into());
    }
    let moved = super::schema::identity_keys(&row.kind)
        .iter()
        .any(|k| row.config.get(*k) != config.get(*k));
    if moved && referenced(tx, name).await? {
        return Err(ThreadsError::RunnerIdentityChanged.into());
    }
    // An accepted move of the backend settings (nothing references the profile): the identity
    // the control plane recorded belongs to the old backend; the next announce records the new.
    sqlx::query(
        "UPDATE threads.runner_profile SET config = $2, version = version + 1, updated_at = $3,
            updated_by = $4, backend_identity = CASE WHEN $5 THEN NULL ELSE backend_identity END
         WHERE name = $1",
    )
    .bind(name)
    .bind(config)
    .bind(now)
    .bind(by)
    .bind(moved)
    .execute(&mut **tx)
    .await?;
    get(tx, name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile").into())
}

/// Enables or disables a profile. Enabling checks [`ProfileRow::enable_allowed`] with the
/// current member count; `acknowledge` records the acknowledgement of a shared profile.
///
/// # Errors
/// `NotFound`, `Conflict` when enabling is not allowed without an acknowledgement.
pub(crate) async fn set_enabled(
    tx: &mut Tx,
    name: &str,
    enabled: bool,
    acknowledge_by: Option<Uuid>,
    member_count: u64,
    now: Timestamp,
) -> Result<ProfileRow, Failure> {
    let mut row = get(tx, name, true).await?.ok_or(ThreadsError::NotFound)?;
    if row.retired_at.is_some() {
        return Err(ThreadsError::RunnerRetired.into());
    }
    if enabled {
        if let Some(by) = acknowledge_by
            && row.cross_thread == "shared"
            && row.acknowledged_at.is_none()
        {
            row.acknowledged_at = Some(now);
            row.acknowledged_by = Some(by);
        }
        if !row.enable_allowed(member_count) {
            return Err(ThreadsError::AcknowledgementRequired.into());
        }
    }
    sqlx::query(
        "UPDATE threads.runner_profile SET enabled = $2, acknowledged_at = $3, acknowledged_by = $4,
            acknowledgement_missing = acknowledgement_missing AND $3::timestamptz IS NULL,
            draining_since = NULL, version = version + 1, updated_at = $5 WHERE name = $1",
    )
    .bind(name)
    .bind(enabled)
    .bind(row.acknowledged_at)
    .bind(row.acknowledged_by)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    get(tx, name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile").into())
}

/// Starts draining a profile (idempotent: a profile already draining keeps its start).
///
/// # Errors
/// `NotFound`, `RunnerRetired`, `RunnerNotEnabled`.
pub(crate) async fn set_draining(
    tx: &mut Tx,
    name: &str,
    now: Timestamp,
) -> Result<(ProfileRow, bool), Failure> {
    let row = get(tx, name, true).await?.ok_or(ThreadsError::NotFound)?;
    if row.retired_at.is_some() {
        return Err(ThreadsError::RunnerRetired.into());
    }
    if !row.enabled {
        return Err(ThreadsError::RunnerNotEnabled.into());
    }
    if row.draining_since.is_some() {
        return Ok((row, false));
    }
    sqlx::query(
        "UPDATE threads.runner_profile SET draining_since = $2, version = version + 1,
            updated_at = $2 WHERE name = $1",
    )
    .bind(name)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let row = get(tx, name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile"))?;
    Ok((row, true))
}

/// What one unpair did: the profile now, and the accounts it names (by service-account name).
#[derive(Debug, Clone)]
pub(crate) struct Retired {
    pub(crate) row: ProfileRow,
    /// `false` when the profile was already retired (nothing was changed).
    pub(crate) changed: bool,
    /// Accounts bound to no other non-retired profile: their tokens are to be revoked.
    pub(crate) to_sign_out: Vec<String>,
    /// Accounts still bound to another non-retired profile: kept.
    pub(crate) kept: Vec<String>,
}

/// Retires (unpairs) a profile, serialized with admission, the claim path and the lease (plan D8):
/// the `threads.capacity_quota` row that `admission::admit` locks, the advisory lock on the
/// profile name that `binding` takes for claims, then the profile row and the lease row. Under
/// those locks no thread is running on it (re-checked), and it records the accounts to sign
/// out, deletes the bindings and expires the lease.
///
/// An already retired profile is returned as it is, without locks.
///
/// # Errors
/// `NotFound`, `RunnerManaged`, `RunnerInUse`.
pub(crate) async fn retire(tx: &mut Tx, name: &str, now: Timestamp) -> Result<Retired, Failure> {
    let first = get(tx, name, false).await?.ok_or(ThreadsError::NotFound)?;
    if first.name == super::local::MANAGED_PROFILE || first.name == super::lima::MANAGED_PROFILE {
        return Err(ThreadsError::RunnerManaged.into());
    }
    let unchanged = |row: ProfileRow| Retired {
        row,
        changed: false,
        to_sign_out: Vec::new(),
        kept: Vec::new(),
    };
    if first.retired_at.is_some() {
        return Ok(unchanged(first));
    }
    // The order of every path that locks several of these: quota, name, profile, lease.
    sqlx::query("SELECT id FROM threads.capacity_quota WHERE id = 1 FOR UPDATE")
        .execute(&mut **tx)
        .await?;
    super::binding::lock_name(tx, name).await?;
    let row = get(tx, name, true).await?.ok_or(ThreadsError::NotFound)?;
    sqlx::query("SELECT 1 FROM threads.runner_lease WHERE profile = $1 FOR UPDATE")
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
    if row.retired_at.is_some() {
        return Ok(unchanged(row));
    }
    let running = super::health::running_on(tx, name, None).await?;
    if running > 0 {
        return Err(ThreadsError::RunnerInUse { running }.into());
    }
    let bound: Vec<String> = sqlx::query_scalar(
        "SELECT b.account FROM threads.runner_binding b WHERE b.profile = $1 ORDER BY b.account",
    )
    .bind(name)
    .fetch_all(&mut **tx)
    .await?;
    let serving: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT o.account FROM threads.runner_binding o
         LEFT JOIN threads.runner_profile p ON p.name = o.profile
         WHERE o.profile <> $1 AND o.account = ANY($2) AND p.retired_at IS NULL",
    )
    .bind(name)
    .bind(&bound)
    .fetch_all(&mut **tx)
    .await?;
    let (kept, to_sign_out): (Vec<String>, Vec<String>) =
        bound.into_iter().partition(|a| serving.contains(a));
    sqlx::query(
        "UPDATE threads.runner_profile SET retired_at = $2, enabled = false,
            draining_since = NULL, retired_accounts = $3, accounts_signed_out_at = NULL,
            version = version + 1, updated_at = $2 WHERE name = $1",
    )
    .bind(name)
    .bind(now)
    .bind(&to_sign_out)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM threads.runner_binding WHERE profile = $1")
        .bind(name)
        .execute(&mut **tx)
        .await?;
    // Expired, not deleted: `last_seen` (renewed_at) stays, and the epoch moves so that late
    // reports of the old control plane are dropped.
    sqlx::query(
        "UPDATE threads.runner_lease SET expires_at = $2, epoch = epoch + 1 WHERE profile = $1",
    )
    .bind(name)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    let row = get(tx, name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile"))?;
    Ok(Retired {
        row,
        changed: true,
        to_sign_out,
        kept,
    })
}

/// Records that the accounts of a retired profile were signed out.
pub(crate) async fn mark_signed_out(
    tx: &mut Tx,
    name: &str,
    now: Timestamp,
) -> Result<(), Failure> {
    sqlx::query(
        "UPDATE threads.runner_profile SET accounts_signed_out_at = $2
         WHERE name = $1 AND retired_at IS NOT NULL AND accounts_signed_out_at IS NULL",
    )
    .bind(name)
    .bind(now)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Writes a profile's config, secret references and `allowed_for` (the caller merged and
/// validated them) and bumps the version.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn update(
    tx: &mut Tx,
    name: &str,
    config: &Value,
    secret_refs: &Value,
    allowed_for: &AllowedFor,
    now: Timestamp,
    by: Option<Uuid>,
    clear_identity: bool,
) -> Result<ProfileRow, Failure> {
    sqlx::query(
        "UPDATE threads.runner_profile SET config = $2, secret_refs = $3, allowed_for = $4,
            version = version + 1, updated_at = $5, updated_by = $6,
            backend_identity = CASE WHEN $7 THEN NULL ELSE backend_identity END
         WHERE name = $1",
    )
    .bind(name)
    .bind(config)
    .bind(secret_refs)
    .bind(serde_json::to_value(allowed_for).map_err(unavailable)?)
    .bind(now)
    .bind(by)
    .bind(clear_identity)
    .execute(&mut **tx)
    .await?;
    get(tx, name, false)
        .await?
        .ok_or_else(|| unavailable("runner profile").into())
}

/// Sets (`Some`) or clears (`None`) a project's default runner.
pub(crate) async fn set_project_default(
    tx: &mut Tx,
    project: Uuid,
    name: Option<&str>,
    now: Timestamp,
    by: Option<Uuid>,
) -> Result<(), Failure> {
    sqlx::query(
        "INSERT INTO threads.project_setting (platform_project_id, default_runner, updated_at, updated_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (platform_project_id) DO UPDATE SET default_runner = EXCLUDED.default_runner,
            version = threads.project_setting.version + 1, updated_at = EXCLUDED.updated_at,
            updated_by = EXCLUDED.updated_by",
    )
    .bind(project)
    .bind(name)
    .bind(now)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// How many projects name each profile as their default.
pub(crate) async fn project_overrides(
    tx: &mut Tx,
) -> Result<std::collections::HashMap<String, i64>, Failure> {
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT default_runner, count(*) FROM threads.project_setting
         WHERE default_runner IS NOT NULL GROUP BY default_runner",
    )
    .fetch_all(&mut **tx)
    .await?;
    Ok(rows.into_iter().collect())
}

/// The number of active human members of the instance (the system user excluded), counted up
/// to a page; more than one means shared runners need the acknowledgement.
///
/// # Errors
/// `Unavailable` when identity cannot be read.
pub async fn human_members(deps: &ThreadsDeps) -> Result<u64, ThreadsError> {
    let cx = crate::sandbox::system(deps);
    let page = deps
        .identity
        .list_users(&cx, None, 200)
        .await
        .map_err(unavailable)?;
    let active = page
        .users
        .iter()
        .filter(|u| u.status == wrapt_identity::UserStatus::Active)
        .count();
    Ok(u64::try_from(active)
        .unwrap_or(u64::MAX)
        .max(if page.next.is_some() { 201 } else { 0 }))
}
