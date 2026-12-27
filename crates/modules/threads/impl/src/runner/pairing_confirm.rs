//! Confirming and cancelling a pending pairing (OV4b).
//!
//! Confirmation is the one moment a machine's key becomes trusted: an administrator with a fresh
//! sign-in names the fingerprint the machine showed. For a **new** profile (made, disabled and
//! bound, at pairing) that only marks the pairing `confirmed`. For an **adoption** the profile
//! moves to the machine in the same transaction: every binding of the profile is replaced by the
//! pairing's account, the lease epoch is incremented in place (owner and expiry stay, so the
//! takeover still waits for the lease's TTL plus `MAX_OPERATION`), and the profile's endpoint is
//! replaced by the machine's. Neither enables the profile.
//!
//! An old paired account left with no binding is revoked after the commit (identity is a separate
//! transaction); revoking twice is harmless, so a failed attempt is retried and then logged.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_threads_api::{RunnerPairingState, ThreadsError};

use super::api::{changed, version_of};
use super::pairing::{self, GUEST_CORE_URL, PairingRow};
use super::{binding, repo};
use crate::ThreadsDeps;
use crate::service::{Failure, Service};

/// What a transaction decided, so the caller can finish outside it.
pub(crate) struct Outcome {
    pub(crate) pairing: PairingRow,
    /// Accounts to revoke once the transaction committed.
    pub(crate) revoke: Vec<Uuid>,
}

/// Serializes with the claims of this profile's name (the lock `authorize_claiming` takes).
async fn lock_profile_name(tx: &mut Tx, profile: &str) -> Result<(), Failure> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("threads.runner_binding:{profile}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The adopted profile's config after the move: the machine's endpoint and the guests' core
/// address replace the old computer's, `guest_core_host` goes, every other key stays.
fn moved_config(old: &Value, docker_host: Option<&str>) -> Value {
    let mut config = old.as_object().cloned().unwrap_or_default();
    if let Some(host) = docker_host {
        config.insert("host".to_owned(), Value::String(host.to_owned()));
    }
    config.insert(
        "guest_core_url".to_owned(),
        Value::String(GUEST_CORE_URL.to_owned()),
    );
    config.remove("guest_core_host");
    Value::Object(config)
}

/// The adopted profile's secret references after the move: the old `host` secret goes when the
/// machine's endpoint replaces the host, the rest stay.
fn moved_secret_refs(old: &Value, host_replaced: bool) -> Value {
    let mut refs = old.as_object().cloned().unwrap_or_default();
    if host_replaced {
        refs.remove("host");
    }
    Value::Object(refs)
}

/// Confirms the pairing `id` in the caller's transaction.
///
/// # Errors
/// `NotFound`, `PairingNotPending`, `FingerprintMismatch`, `RunnerIdentityChanged` (the adopted
/// profile now points at another backend; nothing changed).
pub(crate) async fn confirm(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    fingerprint: &str,
) -> Result<Outcome, Failure> {
    let now = cx.now();
    let by = cx.principal().user_id.as_uuid();
    // A cloud server the pairing's machine belongs to is locked before the pairing row, in the
    // order a destroy takes its locks, and refuses once it is being destroyed (OV4d).
    let first = pairing::get(tx, id, false)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    let servers =
        super::cloud::members::enter(tx, &first.fingerprint, &first.backend_identity, None).await?;
    let row = pairing::get(tx, id, true)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    if row.state()? != RunnerPairingState::Pending {
        return Err(ThreadsError::PairingNotPending.into());
    }
    if row.fingerprint != fingerprint.trim() {
        return Err(ThreadsError::FingerprintMismatch.into());
    }
    super::cloud::members::add(
        tx,
        &servers,
        &row.profile,
        &row.fingerprint,
        &row.backend_identity,
        now,
    )
    .await?;
    let mut revoke = Vec::new();
    if row.adopting {
        lock_profile_name(tx, &row.profile).await?;
        let profile = repo::get(tx, &row.profile, true)
            .await?
            .ok_or(ThreadsError::NotFound)?;
        if profile.backend_identity.as_deref() != Some(row.backend_identity.as_str()) {
            return Err(ThreadsError::RunnerIdentityChanged.into());
        }
        let previous: Vec<String> =
            sqlx::query_scalar("SELECT account FROM threads.runner_binding WHERE profile = $1")
                .bind(&row.profile)
                .fetch_all(&mut **tx)
                .await?;
        sqlx::query("DELETE FROM threads.runner_binding WHERE profile = $1")
            .bind(&row.profile)
            .execute(&mut **tx)
            .await?;
        binding::bind(tx, &row.profile, &row.account_name, now).await?;
        sqlx::query("UPDATE threads.runner_lease SET epoch = epoch + 1 WHERE profile = $1")
            .bind(&row.profile)
            .execute(&mut **tx)
            .await?;
        let config = moved_config(&profile.config, row.docker_host.as_deref());
        // A `host` secret wins over `config.host` when the provider is built, so it goes with
        // the old endpoint; every other secret reference stays.
        let secret_refs = moved_secret_refs(&profile.secret_refs, row.docker_host.is_some());
        sqlx::query(
            "UPDATE threads.runner_profile SET config = $2, secret_refs = $5,
                version = version + 1, updated_at = $3, updated_by = $4 WHERE name = $1",
        )
        .bind(&row.profile)
        .bind(&config)
        .bind(now)
        .bind(by)
        .bind(&secret_refs)
        .execute(&mut **tx)
        .await?;
        // A paired account that served this profile and has no binding left is done: its
        // pairing is replaced and its account revoked after the commit.
        for account in previous {
            if account == row.account_name {
                continue;
            }
            let left: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.runner_binding WHERE account = $1)",
            )
            .bind(&account)
            .fetch_one(&mut **tx)
            .await?;
            if left {
                continue;
            }
            let replaced: Option<Uuid> = sqlx::query_scalar(
                "UPDATE threads.runner_pairing SET state = 'replaced', ended_at = $2, ended_by = $3
                 WHERE account_name = $1 AND state = 'confirmed' RETURNING account_id",
            )
            .bind(&account)
            .bind(now)
            .bind(by)
            .fetch_optional(&mut **tx)
            .await?;
            revoke.extend(replaced);
        }
    } else {
        sqlx::query(
            "UPDATE threads.runner_profile SET version = version + 1, updated_at = $2,
                updated_by = $3 WHERE name = $1",
        )
        .bind(&row.profile)
        .bind(now)
        .bind(by)
        .execute(&mut **tx)
        .await?;
    }
    let version = version_of(
        &repo::get(tx, &row.profile, false)
            .await?
            .ok_or(ThreadsError::NotFound)?,
    )?;
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'confirmed', confirmed_at = $2,
            confirmed_by = $3 WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    let details = |extra: Value| {
        let mut d = json!({
            "runner": row.profile,
            "pairing": id.to_string(),
            "fingerprint": row.fingerprint,
            "hostname": row.hostname,
            "adopting": row.adopting,
        });
        if let (Some(d), Some(extra)) = (d.as_object_mut(), extra.as_object()) {
            d.extend(extra.clone());
        }
        d
    };
    service
        .record_runner(
            tx,
            &row.profile,
            Some(version),
            details(json!({})),
            &changed("pairing_confirmed", Some(&row.profile), Some(version), by),
        )
        .await?;
    if row.adopting {
        service
            .record_runner(
                tx,
                &row.profile,
                Some(version),
                details(json!({"replaced_pairings": revoke.len()})),
                &changed("adopted", Some(&row.profile), Some(version), by),
            )
            .await?;
    }
    let pairing = pairing::get(tx, id, false)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    Ok(Outcome { pairing, revoke })
}

/// Whether anything still points at the profile `name`: a sandbox, a thread that asked for it,
/// the instance default or a project default.
async fn referenced(tx: &mut Tx, deps: &ThreadsDeps, name: &str) -> Result<bool, Failure> {
    if repo::referenced(tx, name).await? {
        return Ok(true);
    }
    let thread: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.thread WHERE requested_runner = $1)",
    )
    .bind(name)
    .fetch_one(&mut **tx)
    .await?;
    let project: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.project_setting WHERE default_runner = $1)",
    )
    .bind(name)
    .fetch_one(&mut **tx)
    .await?;
    let instance = deps
        .settings
        .get(&crate::settings::DEFAULT_RUNNER)
        .is_some_and(|d| d == name);
    Ok(thread || project || instance)
}

/// Cancels the pending pairing `id` in the caller's transaction.
///
/// # Errors
/// `NotFound`, `PairingNotPending`.
pub(crate) async fn cancel(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
) -> Result<Outcome, Failure> {
    let now: Timestamp = cx.now();
    let by = cx.principal().user_id.as_uuid();
    let row = pairing::get(tx, id, true)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    if row.state()? != RunnerPairingState::Pending {
        return Err(ThreadsError::PairingNotPending.into());
    }
    sqlx::query(
        "UPDATE threads.runner_pairing SET state = 'cancelled', ended_at = $2, ended_by = $3
         WHERE id = $1",
    )
    .bind(id)
    .bind(now)
    .bind(by)
    .execute(&mut **tx)
    .await?;
    let mut version = None;
    let mut deleted = false;
    if !row.adopting {
        // The profile was made for this pairing: its account's bindings go, and the profile
        // itself when nothing refers to it. An adoption leaves everything to the old controller.
        lock_profile_name(tx, &row.profile).await?;
        sqlx::query("DELETE FROM threads.runner_binding WHERE account = $1 AND profile = $2")
            .bind(&row.account_name)
            .bind(&row.profile)
            .execute(&mut **tx)
            .await?;
        if repo::get(tx, &row.profile, true).await?.is_some()
            && !referenced(tx, &service.deps, &row.profile).await?
        {
            sqlx::query("DELETE FROM threads.runner_binding WHERE profile = $1")
                .bind(&row.profile)
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM threads.runner_lease WHERE profile = $1")
                .bind(&row.profile)
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM threads.runner_profile WHERE name = $1")
                .bind(&row.profile)
                .execute(&mut **tx)
                .await?;
            deleted = true;
        } else if let Some(p) = repo::get(tx, &row.profile, false).await? {
            version = Some(version_of(&p)?);
        }
    } else if let Some(p) = repo::get(tx, &row.profile, false).await? {
        version = Some(version_of(&p)?);
    }
    service
        .record_runner(
            tx,
            &row.profile,
            version,
            json!({
                "runner": row.profile,
                "pairing": id.to_string(),
                "fingerprint": row.fingerprint,
                "adopting": row.adopting,
                "profile_deleted": deleted,
            }),
            &changed("pairing_cancelled", Some(&row.profile), version, by),
        )
        .await?;
    let pairing = pairing::get(tx, id, false)
        .await?
        .ok_or(ThreadsError::NotFound)?;
    Ok(Outcome {
        pairing,
        revoke: vec![row.account_id],
    })
}

/// Ends the live pairings of the profile `name` in the transaction that unpairs it (OV4e unpair
/// with OV4b pairing): a pending one is `cancelled`, so it can no longer be confirmed and its
/// machine forgets it, and a confirmed one is `replaced`, so its machine stops and the status call
/// never issues a token for an unpaired runner's account. Returns the accounts to revoke after the
/// commit.
///
/// # Errors
/// Database errors.
pub(crate) async fn end_for_unpaired(
    tx: &mut Tx,
    name: &str,
    now: Timestamp,
    by: Uuid,
) -> Result<Vec<Uuid>, Failure> {
    let ended: Vec<Uuid> = sqlx::query_scalar(
        "UPDATE threads.runner_pairing
            SET state = CASE state WHEN 'pending' THEN 'cancelled' ELSE 'replaced' END,
                ended_at = $2, ended_by = $3
          WHERE profile = $1 AND state IN ('pending', 'confirmed')
          RETURNING account_id",
    )
    .bind(name)
    .bind(now)
    .bind(by)
    .fetch_all(&mut **tx)
    .await?;
    Ok(ended)
}

/// Revokes the accounts of pairings that ended, after the transaction that ended them committed.
/// Revoking twice is harmless, so a failure is tried again and then logged.
pub(crate) async fn revoke_after_commit(deps: &ThreadsDeps, accounts: &[Uuid]) {
    // The links of pairings that ended stop taking streams at once; a confirmation wakes the
    // hub so its streams open (OV4c D6).
    if let Some(hub) = deps.pairing.link_hub() {
        hub.notify_ended(accounts);
    }
    for account in accounts {
        for attempt in 1..=3u8 {
            match deps
                .identity
                .service_accounts()
                .revoke(&crate::sandbox::system(deps), *account)
                .await
            {
                Ok(()) => break,
                Err(wrapt_identity::IdentityError::NotFound) => break,
                Err(error) if attempt == 3 => {
                    tracing::warn!(%error, "revoking the account of an ended pairing failed");
                }
                Err(_) => tokio::time::sleep(std::time::Duration::from_millis(200)).await,
            }
        }
    }
}
