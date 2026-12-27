//! Pool operations the internal sandbox API (G6) and the lifecycle call: seat delivery behind the
//! release barrier, limit reports with rotation, credential write-back, release confirmation and
//! the lease-fence check. Each function runs its own retried transaction.
//!
//! Generation fencing (`409 stale_generation`) is the caller's; the lease fence is checked here:
//! a stale fence answers [`ThreadsError::LeaseMoved`] and changes nothing.

use std::collections::BTreeMap;

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_threads_api::internal::{
    LimitAck, LimitReport, LimitSignal, SeatDelivery, SeatSecret, WriteBackAck,
};
use wrapt_threads_api::{
    CredentialId, CredentialType, DriverCommandKind, LeaseId, LeaseRotatedV1, LeaseState, ThreadId,
    ThreadStatus, ThreadsError, WaitingReason,
};

use super::{
    Announce, BucketRow, DEFAULT_COOLING_SECONDS, LeaseRow, Pool, emit_bucket_status,
    emit_thread_event,
};
use crate::admission::{LeaseOutcome, LeaseRequest};
use crate::repo::{self, ThreadRow, Which};
use crate::service::{Failure, Service, diff, unavailable};
use crate::{SCHEMA, ThreadsDeps};

fn pool_of(deps: &ThreadsDeps) -> Pool {
    Pool::new(deps.events.clone(), deps.clock.clone())
}

fn which(key: &str) -> Result<Which, ThreadsError> {
    repo::parse_key(key).ok_or(ThreadsError::NotFound)
}

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.pool", deps.clock.clone())
}

fn plus_seconds(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

fn lease_request(row: &ThreadRow, now: Timestamp) -> LeaseRequest {
    LeaseRequest {
        thread_id: ThreadId::from_uuid(row.id),
        thread_number: row.number,
        owner: wrapt_core::id::UserId::from_uuid(row.owner_id),
        agent: row.agent,
        provider: super::provider_for(row.agent, &row.model),
        kind: row.kind,
        now,
        runner: None,
    }
}

async fn lease_with_fence(
    tx: &mut Tx,
    thread: Uuid,
    fence: i64,
) -> Result<Option<LeaseRow>, ThreadsError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM threads.pool_lease l
         WHERE l.thread_id = $1 AND l.fence = $2 AND l.state <> 'released'",
        LeaseRow::COLUMNS
    )))
    .bind(thread)
    .bind(fence)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    row.as_ref().map(LeaseRow::from_row).transpose()
}

pub(crate) async fn active_lease(
    tx: &mut Tx,
    thread: Uuid,
) -> Result<Option<LeaseRow>, ThreadsError> {
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM threads.pool_lease l WHERE l.thread_id = $1 AND l.state = 'active'",
        LeaseRow::COLUMNS
    )))
    .bind(thread)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    row.as_ref().map(LeaseRow::from_row).transpose()
}

/// Whether `fence` is the fence of the thread's active lease. A driver call carrying any other
/// fence (a replaced or released lease) must be refused with `410 lease_moved`.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown key, [`ThreadsError::Unavailable`] on a store failure.
pub async fn lease_fence_is_current(
    deps: &ThreadsDeps,
    thread_key: &str,
    fence: i64,
) -> Result<bool, ThreadsError> {
    let which = which(thread_key)?;
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let row = repo::read_system(tx, which, false).await?;
            Ok::<_, Failure>(
                active_lease(tx, row.id)
                    .await?
                    .is_some_and(|l| l.fence == fence),
            )
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The holder's sandbox confirmed that the credential is gone (the driver acknowledged
/// `scrub_credentials` or `stop`, or the control plane reported the machine detached or
/// terminated): completes every `releasing` lease of the thread, frees the slots and emits
/// `threads.lease.released`. Idempotent. Call it **before**
/// [`crate::handover::complete_scrubbing`] when both apply. Returns how many leases it completed.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown key, [`ThreadsError::Unavailable`] on a store failure.
pub async fn confirm_released(deps: &ThreadsDeps, thread_key: &str) -> Result<usize, ThreadsError> {
    let which = which(thread_key)?;
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, which, false).await?;
            let freed = deps
                .leases
                .confirm_released(tx, ThreadId::from_uuid(row.id))
                .await?;
            if freed > 0 {
                super::jobs::nudge_dispatch(&deps, tx).await?;
            }
            Ok::<_, Failure>(freed)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The credential of the lease with `fence`, for the sandbox that holds it. The plaintext goes
/// only to this caller, which must send it with `Cache-Control: no-store` and never log it.
///
/// * the fence names no live lease of the thread: [`ThreadsError::LeaseMoved`];
/// * the lease is `releasing`, or an earlier lease of the thread on the same credential still is
///   (its machine has not confirmed the scrub): [`ThreadsError::ScrubPending`];
/// * no key configured: [`ThreadsError::SeatStoreUnconfigured`].
///
/// A successful delivery is audited as `threads.seat.delivered` without content.
///
/// # Errors
/// As above, and [`ThreadsError::NotFound`] for an unknown key.
pub async fn deliver_seat(
    deps: &ThreadsDeps,
    thread_key: &str,
    fence: i64,
) -> Result<SeatDelivery, ThreadsError> {
    let which = which(thread_key)?;
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        Box::pin(async move { deliver_in(tx, &deps, which, fence).await })
    })
    .await
    .map_err(ThreadsError::from)
}

async fn deliver_in(
    tx: &mut Tx,
    deps: &ThreadsDeps,
    which: Which,
    fence: i64,
) -> Result<SeatDelivery, Failure> {
    let row = repo::read_system(tx, which, false).await?;
    let Some(lease) = lease_with_fence(tx, row.id, fence).await? else {
        return Err(ThreadsError::LeaseMoved.into());
    };
    if lease.state == LeaseState::Releasing {
        return Err(ThreadsError::ScrubPending.into());
    }
    let earlier_pending: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM threads.pool_lease
         WHERE thread_id = $1 AND credential_id = $2 AND state = 'releasing' AND id <> $3)",
    )
    .bind(row.id)
    .bind(lease.credential_id)
    .bind(lease.id)
    .fetch_one(&mut **tx)
    .await?;
    if earlier_pending {
        return Err(ThreadsError::ScrubPending.into());
    }
    let cred = sqlx::query(
        "SELECT credential_type, ciphertext, nonce, login_revision FROM threads.pool_credential
         WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(lease.credential_id)
    .fetch_optional(&mut **tx)
    .await?
    .ok_or(ThreadsError::LeaseMoved)?;
    let ty: String = cred.try_get("credential_type")?;
    let credential_type: CredentialType = ty.parse().map_err(|_| unavailable("credential type"))?;
    // An API key is an `external` non-seat endpoint: never delivered to a thread that carries a
    // restricted data class (ADR-0118 decision 5, D11; the backstop of the OS5c-1 gate).
    if super::is_api_key(credential_type) && !row.class_set()?.is_empty() {
        return Err(ThreadsError::NoEligibleSeat.into());
    }
    let ciphertext: Vec<u8> = cred.try_get("ciphertext")?;
    let nonce: Vec<u8> = cred.try_get("nonce")?;
    let login_revision: i64 = cred.try_get("login_revision")?;
    let secret = deps.seats.open(credential_type, &ciphertext, &nonce)?;
    audit::record(
        tx,
        AuditDraft::new(
            AuditCategory::SensitiveRead,
            "threads.seat.delivered",
            AuditOutcome::Success,
        )
        .subject(row.key().parse().map_err(unavailable)?, row.id)
        .details(json!({"fence": fence})),
    )
    .await?;
    Ok(SeatDelivery {
        lease_id: LeaseId::from_uuid(lease.id),
        fence: u64::try_from(fence).map_err(unavailable)?,
        credential_id: CredentialId::from_uuid(lease.credential_id),
        credential_type,
        secret,
        login_revision: u64::try_from(login_revision).map_err(unavailable)?,
    })
}

/// Stores a refreshed credential (Codex rotates refresh tokens) after re-sealing it. Only the
/// sandbox that holds the credential's live lease may write it: the thread's lease with `fence`
/// must be `active` (or `releasing`, to flush before the detach) and name this credential, else
/// [`ThreadsError::LeaseMoved`].
///
/// Several threads of a host runner share one Codex file and write back the same changes
/// (ADR-0054, 2026-12-09), so a late write-back must not replace a newer one: a content of an
/// older login (`login_revision` below the stored one) and a Codex pair the stored one is known
/// to be at least as new as ([`codex_newer`](super::freshness::codex_newer)) are answered
/// `stored: false` and change nothing.
///
/// # Errors
/// As above, [`ThreadsError::SeatStoreUnconfigured`] without a key.
pub async fn write_back(
    deps: &ThreadsDeps,
    credential: CredentialId,
    thread_key: &str,
    fence: i64,
    content: &SeatSecret,
    login_revision: Option<u64>,
) -> Result<WriteBackAck, ThreadsError> {
    let which = which(thread_key)?;
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        let cx = cx.clone();
        let content = content.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, which, false).await?;
            let lease = lease_with_fence(tx, row.id, fence)
                .await?
                .filter(|l| l.credential_id == credential.as_uuid())
                .ok_or(ThreadsError::LeaseMoved)?;
            let cred = sqlx::query(
                "SELECT credential_type, ciphertext, nonce, login_revision FROM threads.pool_credential
                 WHERE id = $1 AND revoked_at IS NULL FOR UPDATE",
            )
            .bind(lease.credential_id)
            .fetch_optional(&mut **tx)
            .await?
            .ok_or(ThreadsError::LeaseMoved)?;
            let ty: String = cred.try_get("credential_type")?;
            let credential_type: CredentialType =
                ty.parse().map_err(|_| unavailable("credential type"))?;
            let current = deps.seats.open(
                credential_type,
                &cred.try_get::<Vec<u8>, _>("ciphertext")?,
                &cred.try_get::<Vec<u8>, _>("nonce")?,
            )?;
            let unchanged = Ok::<_, Failure>(WriteBackAck {
                credential_id: credential,
                stored: false,
            });
            if current.expose() == content.expose() {
                return unchanged;
            }
            // An API key never changes in the guest: a write-back of one is refused (OS5c-1).
            if super::is_api_key(credential_type) {
                tracing::warn!("an API-key credential write-back was refused");
                return Err(crate::service::invalid(
                    "/content",
                    "An API key is never written back.",
                )
                .into());
            }
            let stored_revision: i64 = cred.try_get("login_revision")?;
            if login_revision.is_some_and(|r| i64::try_from(r).is_ok_and(|r| r < stored_revision))
            {
                tracing::info!("a write-back of an earlier Codex login was ignored");
                return unchanged;
            }
            // The guest is untrusted (F2-5): a refresh keeps the account; anything else is
            // refused and the stored credential stays as it was.
            if credential_type == CredentialType::CodexAuthJson
                && !same_codex_account(current.expose(), content.expose())
            {
                tracing::warn!("a Codex credential write-back was refused: not the same account");
                return Err(crate::service::invalid(
                    "/content",
                    "The credential is not a refresh of the stored account.",
                )
                .into());
            }
            if credential_type == CredentialType::CodexAuthJson
                && super::freshness::codex_newer(content.expose(), current.expose()) == Some(false)
            {
                tracing::info!("an older Codex credential write-back was ignored");
                return unchanged;
            }
            let sealed = deps.seats.seal(credential_type, content.expose())?;
            sqlx::query(
                "UPDATE threads.pool_credential SET ciphertext = $2, nonce = $3, key_id = $4,
                        fingerprint = $5, rotated_at = $6 WHERE id = $1",
            )
            .bind(lease.credential_id)
            .bind(&sealed.ciphertext)
            .bind(&sealed.nonce)
            .bind(&sealed.key_id)
            .bind(&sealed.fingerprint)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
            Ok(WriteBackAck {
                credential_id: credential,
                stored: true,
            })
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The longest a driver-reported limit may cool a bucket: the five-hour window.
const MAX_COOLING_SECONDS: i64 = 5 * 3600;
/// The same when the weekly window is spent.
const MAX_WEEKLY_COOLING_SECONDS: i64 = 7 * 24 * 3600;
/// A thread rotates for a limit hit at most once in this time.
const ROTATION_WINDOW_SECONDS: i64 = 600;

/// The largest `auth.json` a write-back may store.
const MAX_AUTH_JSON_BYTES: usize = 64 * 1024;

/// The account an `auth.json` belongs to: `tokens.account_id`, else the API key.
fn codex_identity(json: &str) -> Option<Option<String>> {
    if json.len() > MAX_AUTH_JSON_BYTES {
        return None;
    }
    let v: serde_json::Value = serde_json::from_str(json).ok()?;
    let obj = v.as_object()?;
    let text = |v: Option<&serde_json::Value>| v.and_then(|x| x.as_str()).map(str::to_owned);
    let tokens = obj.get("tokens");
    let account = text(tokens.and_then(|t| t.get("account_id")));
    let api_key = text(obj.get("OPENAI_API_KEY")).filter(|k| !k.is_empty());
    // A usable credential: an API key, or an account with its access token.
    let usable = api_key.is_some()
        || text(tokens.and_then(|t| t.get("access_token"))).is_some_and(|t| !t.is_empty());
    if !usable {
        return None;
    }
    Some(account.or(api_key))
}

/// A refreshed `auth.json` is a JSON object of the same account as the stored one.
fn same_codex_account(current: &str, new: &str) -> bool {
    match (codex_identity(current), codex_identity(new)) {
        // A stored credential without an identity cannot vouch for a replacement.
        (Some(Some(a)), Some(Some(b))) => a == b,
        _ => false,
    }
}

/// A driver's rate-limit hit or window reading for the lease with `report.lease_fence`.
///
/// * `window_report`: updates the bucket's window meters (source `driver`) and nothing else.
/// * `limit_hit`: the bucket cools until `resets_at` (one hour when absent or past), emits
///   `threads.bucket.status_changed`, and the thread moves to another eligible bucket: the old
///   lease goes `releasing` (the restarted driver drops the old credential), a new lease is
///   written, `threads.lease.rotated` is emitted and `restart_driver` is queued. With no other
///   seat the thread keeps its lease and waits (`waiting_reason = capacity`); the `uncool` job
///   resumes it at `cooling_until`.
///
/// A fence that is not the active lease's answers [`ThreadsError::LeaseMoved`] and changes
/// nothing: a late report never cools the replacement bucket.
///
/// # Errors
/// As above; [`ThreadsError::Invalid`] for a percentage outside 0 to 100.
pub async fn report_limit(
    deps: &ThreadsDeps,
    thread_key: &str,
    report: &LimitReport,
) -> Result<LimitAck, ThreadsError> {
    let which = which(thread_key)?;
    for (pointer, pct) in [
        ("/five_hour_pct", report.five_hour_pct),
        ("/weekly_pct", report.weekly_pct),
    ] {
        if pct.is_some_and(|p| !(0.0..=100.0).contains(&p)) {
            return Err(crate::service::invalid(
                pointer,
                "Use a percentage from 0 to 100.",
            ));
        }
    }
    let fence = i64::try_from(report.lease_fence).map_err(unavailable)?;
    let service = Service::new(deps.clone());
    let cx = system(deps);
    let (ack, appended) = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let service = service.clone();
        let cx = cx.clone();
        let report = report.clone();
        Box::pin(async move {
            let mut row = repo::read_system(tx, which, true).await?;
            match report.signal {
                LimitSignal::WindowReport => Ok((
                    service.window_report(tx, &cx, &row, fence, &report).await?,
                    Vec::new(),
                )),
                LimitSignal::LimitHit => service.limit_hit(tx, &cx, &mut row, fence, &report).await,
            }
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    crate::chat::publish(deps, &appended).await;
    Ok(ack)
}

impl Service {
    async fn window_report(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
        fence: i64,
        report: &LimitReport,
    ) -> Result<LimitAck, Failure> {
        let lease = lease_with_fence(tx, row.id, fence)
            .await?
            .ok_or(ThreadsError::LeaseMoved)?;
        let both = report.five_hour_pct.is_some() && report.weekly_pct.is_some();
        for (window, pct, resets) in [
            ("five_hour", report.five_hour_pct, report.resets_at),
            (
                "weekly",
                report.weekly_pct,
                if both { None } else { report.resets_at },
            ),
        ] {
            let Some(pct) = pct else { continue };
            sqlx::query(
                "INSERT INTO threads.pool_usage (bucket_id, window_kind, used_pct, resets_at, reported_at, source)
                 VALUES ($1, $2, $3, $4, $5, 'driver')
                 ON CONFLICT (bucket_id, window_kind) DO UPDATE SET
                    used_pct = EXCLUDED.used_pct, resets_at = EXCLUDED.resets_at,
                    reported_at = EXCLUDED.reported_at, source = EXCLUDED.source",
            )
            .bind(lease.bucket_id)
            .bind(window)
            .bind(pct)
            .bind(resets)
            .bind(cx.now())
            .execute(&mut **tx)
            .await?;
        }
        Ok(LimitAck {
            cooling: false,
            rotated: false,
            waiting_until: None,
        })
    }

    async fn limit_hit(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
        fence: i64,
        report: &LimitReport,
    ) -> Result<(LimitAck, Vec<crate::chat::Appended>), Failure> {
        let now = cx.now();
        let lease = active_lease(tx, row.id)
            .await?
            .filter(|l| l.fence == fence)
            .ok_or(ThreadsError::LeaseMoved)?;
        let mut bucket = BucketRow::lock(tx, lease.bucket_id)
            .await?
            .ok_or_else(|| unavailable("bucket"))?;
        // The report comes from the guest (F2-4): a reset is at most one provider window away,
        // the five-hour window unless the weekly one is spent.
        let horizon = plus_seconds(
            now,
            if report.weekly_pct.is_some_and(|p| p >= 99.9) {
                MAX_WEEKLY_COOLING_SECONDS
            } else {
                MAX_COOLING_SECONDS
            },
        );
        let until = report
            .resets_at
            .filter(|t| t.as_microsecond() > now.as_microsecond())
            .unwrap_or_else(|| plus_seconds(now, DEFAULT_COOLING_SECONDS))
            .min(horizon);
        let from = bucket.status;
        if matches!(
            from,
            wrapt_threads_api::BucketStatus::Ok | wrapt_threads_api::BucketStatus::Cooling
        ) {
            let until = bucket
                .cooling_until
                .filter(|t| {
                    from == wrapt_threads_api::BucketStatus::Cooling
                        && t.as_microsecond() > until.as_microsecond()
                })
                .unwrap_or(until);
            bucket.status = wrapt_threads_api::BucketStatus::Cooling;
            bucket.cooling_until = Some(until);
            bucket.version = bucket
                .version
                .next()
                .ok_or_else(|| unavailable("version"))?;
            sqlx::query(
                "UPDATE threads.capacity_bucket SET status = 'cooling', cooling_until = $2,
                        version = $3, updated_at = $4 WHERE id = $1",
            )
            .bind(bucket.id)
            .bind(until)
            .bind(bucket.version)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            if from != wrapt_threads_api::BucketStatus::Cooling {
                emit_bucket_status(&self.deps, tx, &bucket, from).await?;
            }
        }
        let cooling_until = bucket.cooling_until;
        if self.try_rotate(tx, cx, row, &lease, "limit_hit").await? {
            self.clear_capacity_wait(tx, cx, row).await?;
            return Ok((
                LimitAck {
                    cooling: true,
                    rotated: true,
                    waiting_until: None,
                },
                Vec::new(),
            ));
        }
        let mut appended = Vec::new();
        if self.set_capacity_wait(tx, cx, row).await? {
            // THR-FR-123: tell the chat when the wait is expected to end.
            let generation: i64 =
                sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                    .bind(row.id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .unwrap_or(0);
            let mut data = serde_json::json!({
                "code": "capacity.waiting",
                "text": match cooling_until {
                    Some(at) => format!(
                        "Waiting for capacity; resumes at {}",
                        utc_hhmm(at)
                    ),
                    None => "Waiting for capacity".to_owned(),
                },
            });
            if let (Some(at), Some(map)) = (cooling_until, data.as_object_mut()) {
                map.insert("resumes_at".to_owned(), serde_json::json!(at));
            }
            appended.push(
                crate::chat::append(
                    tx,
                    row.id,
                    row.number,
                    generation,
                    crate::chat::NewChatEvent {
                        parent: None,
                        event_id: Uuid::now_v7(),
                        at: now,
                        turn: None,
                        origin: wrapt_threads_api::EventOrigin::System,
                        kind: "system".to_owned(),
                        data,
                    },
                )
                .await?,
            );
        }
        Ok((
            LimitAck {
                cooling: true,
                rotated: false,
                waiting_until: cooling_until,
            },
            appended,
        ))
    }

    /// Moves the thread from `old` to another eligible bucket: the old lease goes `releasing`
    /// (reason `reason`), the new one is written with the next fence, `threads.lease.rotated`
    /// is emitted and `restart_driver` queued. Returns false, leaving `old` active, when no other
    /// seat is free.
    pub(crate) async fn try_rotate(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &ThreadRow,
        old: &LeaseRow,
        reason: &str,
    ) -> Result<bool, Failure> {
        let now = cx.now();
        // One rotation for a limit per thread per window, whoever asks (the report or the
        // `uncool` job): a guest that keeps reporting limits waits instead of cooling every
        // seat it can reach (F2-4).
        if reason == "limit_hit" {
            let rotated_lately: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.pool_lease
                                WHERE thread_id = $1 AND release_reason = 'limit_hit'
                                  AND release_requested_at > $2)",
            )
            .bind(row.id)
            .bind(plus_seconds(now, -ROTATION_WINDOW_SECONDS))
            .fetch_one(&mut **tx)
            .await?;
            if rotated_lately {
                return Ok(false);
            }
        }
        sqlx::query(
            "UPDATE threads.pool_lease SET state = 'releasing', release_requested_at = $2,
                    release_reason = left($3, 200) WHERE id = $1",
        )
        .bind(old.id)
        .bind(now)
        .bind(reason)
        .execute(&mut **tx)
        .await?;
        let pool = pool_of(&self.deps);
        let outcome = pool
            .lease(tx, &lease_request(row, now), Announce::Nothing)
            .await?;
        let LeaseOutcome::Leased(grant) = outcome else {
            sqlx::query(
                "UPDATE threads.pool_lease SET state = 'active', release_requested_at = NULL,
                        release_reason = NULL WHERE id = $1",
            )
            .bind(old.id)
            .execute(&mut **tx)
            .await?;
            return Ok(false);
        };
        let new_id = grant.lease_id.ok_or_else(|| unavailable("lease id"))?;
        let labels = sqlx::query(
            "SELECT nb.label AS new_label, ob.label AS old_label
             FROM threads.pool_lease nl
             JOIN threads.capacity_bucket nb ON nb.id = nl.bucket_id
             JOIN threads.capacity_bucket ob ON ob.id = $2
             WHERE nl.id = $1",
        )
        .bind(new_id)
        .bind(old.bucket_id)
        .fetch_one(&mut **tx)
        .await?;
        emit_thread_event(
            &self.deps.events,
            tx,
            row,
            "threads.lease.rotated",
            &LeaseRotatedV1 {
                lease_id: new_id,
                previous_lease_id: old.id,
                bucket: super::account::public_label(&labels.try_get::<String, _>("new_label")?),
                previous_bucket: super::account::public_label(
                    &labels.try_get::<String, _>("old_label")?,
                ),
                fence: grant.fence.unwrap_or_default(),
                reason: reason.to_owned(),
            },
        )
        .await?;
        self.enqueue_driver_command(
            tx,
            cx,
            row.id,
            DriverCommandKind::RestartDriver,
            &json!({"reason": reason}),
        )
        .await?;
        Ok(true)
    }

    /// The thread keeps its lease and shows "Waiting for capacity" (`waiting_reason = capacity`).
    pub(crate) async fn set_capacity_wait(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<bool, Failure> {
        if !matches!(row.status, ThreadStatus::Idle | ThreadStatus::Running)
            || row.waiting_reason == Some(WaitingReason::Capacity)
        {
            return Ok(false);
        }
        let before = row.waiting_reason;
        row.waiting_reason = Some(WaitingReason::Capacity);
        repo::save(tx, cx, row).await?;
        let mut changes = BTreeMap::new();
        diff(&mut changes, "waiting_reason", &before, &row.waiting_reason)?;
        self.emit_updated(tx, row, changes).await?;
        Ok(true)
    }

    /// Clears `waiting_reason = capacity` after a rotation or when the bucket is usable again.
    pub(crate) async fn clear_capacity_wait(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut ThreadRow,
    ) -> Result<(), Failure> {
        if row.waiting_reason != Some(WaitingReason::Capacity) {
            return Ok(());
        }
        let before = row.waiting_reason;
        row.waiting_reason = None;
        repo::save(tx, cx, row).await?;
        let mut changes = BTreeMap::new();
        diff(&mut changes, "waiting_reason", &before, &row.waiting_reason)?;
        self.emit_updated(tx, row, changes).await
    }
}

/// The time of day in UTC as `HH:MM`.
fn utc_hhmm(at: Timestamp) -> String {
    let minutes = at
        .as_microsecond()
        .div_euclid(60_000_000)
        .rem_euclid(24 * 60);
    format!("{:02}:{:02}", minutes / 60, minutes % 60)
}
