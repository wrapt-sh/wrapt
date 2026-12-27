//! Issued provider tokens (ADR-0057 control 6): the store, the revocation engine and the sweep.
//!
//! A connector that issues short-lived tokens (GitHub installation tokens minted for a thread)
//! hands each one to [`Integrations::record_issued_token`]. The token is sealed with the
//! credential store's envelope (associated data `issued_token ‖ row id`) and kept only while it
//! can still be revoked: the sealed columns are cleared when the row is final.
//!
//! Revoking is a state machine on the row: `live` → `revoking` (a request) → `revoked` (the
//! provider no longer accepts the token) or `expired`. An attempt claims the row in a short
//! transaction, calls the connector's [`TokenRevoker`] outside any transaction and settles the
//! row with its audit entry in a second one. Failed attempts are retried with backoff by the
//! `integrations.issued_tokens` job until the token expires or twelve attempts were made.

use std::collections::BTreeMap;
use std::time::Duration;

use secrecy::ExposeSecret as _;
use serde_json::json;
use sqlx::FromRow;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_integrations_api::ConnectionId;
use wrapt_integrations_api::domain::RevokeReason;
use wrapt_integrations_api::sdk::{
    ConnSelector, ConnectorError, NewTrackedToken, RevocationSummary, TrackedToken,
    TrackedTokenQuery, TrackedTokenState,
};

use crate::SCHEMA;
use crate::crypto::Sealed;
use crate::error::{CoreError, CoreResult};
use crate::jobs::error_code;
use crate::service::Integrations;
use crate::util::plus_secs;

/// The most revocation attempts a token gets.
pub const MAX_ATTEMPTS: i32 = 12;

/// How long an attempt holds its claim before another may retry (its call must finish sooner).
const CLAIM_SECS: i64 = 120;

/// The most rows one job run attempts, and the most connections it sweeps.
const BATCH: i64 = 100;

/// The associated-data label of the sealed token.
const LABEL: &str = "issued_token";

/// The audit action of a settled attempt.
const AUDIT_ACTION: &str = "integrations.issued_token.revoked";

/// `SELECT` of the public columns of `integrations.issued_token` followed by `$tail`.
macro_rules! select_token {
    ($tail:literal) => {
        concat!(
            "SELECT id, provider, connection_id, holder, account, resources, permissions, \
             restricted, issued_at, expires_at, state, revoke_reason, revoke_requested_at, \
             revoked_at, attempts FROM integrations.issued_token ",
            $tail
        )
    };
}

#[derive(FromRow)]
struct TokenRow {
    id: Uuid,
    provider: String,
    connection_id: Uuid,
    holder: String,
    account: String,
    resources: Vec<String>,
    permissions: serde_json::Value,
    restricted: bool,
    issued_at: Timestamp,
    expires_at: Timestamp,
    state: String,
    revoke_reason: Option<String>,
    revoke_requested_at: Option<Timestamp>,
    revoked_at: Option<Timestamp>,
    attempts: i32,
}

impl TokenRow {
    fn into_token(self) -> CoreResult<TrackedToken> {
        let state = TrackedTokenState::parse(&self.state)
            .ok_or_else(|| CoreError::Invariant(format!("issued token state `{}`", self.state)))?;
        let permissions: BTreeMap<String, String> = serde_json::from_value(self.permissions)?;
        Ok(TrackedToken {
            id: self.id,
            provider: self.provider,
            connection: ConnectionId::from_uuid(self.connection_id),
            holder: self.holder,
            account: self.account,
            resources: self.resources,
            permissions,
            restricted: self.restricted,
            issued_at: self.issued_at,
            expires_at: self.expires_at,
            state,
            revoke_reason: self.revoke_reason.as_deref().and_then(RevokeReason::parse),
            revoke_requested_at: self.revoke_requested_at,
            revoked_at: self.revoked_at,
            attempts: u32::try_from(self.attempts).unwrap_or(0),
        })
    }
}

/// A claimed row: what an attempt needs, with the sealed token. Never `Debug`.
#[derive(FromRow)]
struct Claimed {
    provider: String,
    connection_id: Uuid,
    holder: String,
    account: String,
    resources: Vec<String>,
    revoke_reason: Option<String>,
    attempts: i32,
    ciphertext: Vec<u8>,
    nonce: Vec<u8>,
    wrapped_dek: Vec<u8>,
    key_ref: String,
    enc_version: i32,
}

/// `(provider, holder, account, resources, reason, attempts)` of a row settled expired.
type ExpiredRow = (String, String, String, Vec<String>, Option<String>, i32);

/// What a job run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct IssuedTokensRun {
    /// Rows settled `expired`.
    pub expired: usize,
    /// Revocation attempts made.
    pub attempted: usize,
    /// Rows settled `revoked`.
    pub revoked: usize,
    /// Rows the sweep asked to revoke.
    pub swept: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Attempt {
    Revoked,
    Failed,
    Expired,
    Skipped,
}

/// The details of an audit entry about one token.
struct Facts<'a> {
    provider: &'a str,
    holder: &'a str,
    account: &'a str,
    resources: &'a [String],
    reason: Option<&'a str>,
}

async fn audit_attempt(
    tx: &mut Tx,
    cx: &Ctx,
    facts: &Facts<'_>,
    outcome: AuditOutcome,
    attempt: i32,
    error: Option<&str>,
) -> CoreResult<()> {
    let mut draft =
        AuditDraft::new(AuditCategory::Security, AUDIT_ACTION, outcome).details(json!({
            "provider": facts.provider,
            "holder": facts.holder,
            "account": facts.account,
            "resources": facts.resources,
            "reason": facts.reason,
            "attempt": attempt,
            "error": error,
        }));
    draft.request_id = Some(cx.request_id());
    audit::record(tx, draft).await?;
    Ok(())
}

/// The wait before the next attempt after a failed one: `2^(attempts-1)` minutes, at most ten,
/// and never less than the provider's `Retry-After`.
fn backoff(attempts: i32, error: &ConnectorError) -> Duration {
    let exp = u32::try_from(attempts.saturating_sub(1))
        .unwrap_or(0)
        .min(10);
    let minutes = 2u64.saturating_pow(exp).min(10);
    let base = Duration::from_secs(minutes * 60);
    match error {
        ConnectorError::RateLimited { retry_after } => base.max(*retry_after),
        _ => base,
    }
}

fn after(at: Timestamp, wait: Duration) -> Timestamp {
    plus_secs(at, i64::try_from(wait.as_secs()).unwrap_or(i64::MAX / 4))
}

impl Integrations {
    /// Stores a token a connector issued, sealed, as a `live` row. Returns its id.
    ///
    /// # Errors
    /// [`CoreError::KeyMissing`] without an encryption key; database failures (an unknown
    /// connection violates the foreign key).
    pub async fn record_issued_token(
        &self,
        cx: &Ctx,
        provider: &str,
        token: NewTrackedToken,
    ) -> CoreResult<Uuid> {
        let id = Uuid::now_v7();
        let sealed = self
            .0
            .credentials
            .seal_aux(LABEL, id, token.token.expose_secret())
            .await?;
        let permissions = serde_json::to_value(&token.permissions)?;
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        sqlx::query(
            "INSERT INTO integrations.issued_token (id, provider, connection_id, holder, account, \
             resources, permissions, restricted, issued_at, expires_at, state, ciphertext, nonce, \
             wrapped_dek, key_ref, enc_version) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, 'live', $11, $12, $13, $14, $15)",
        )
        .bind(id)
        .bind(provider)
        .bind(token.connection.as_uuid())
        .bind(&token.holder)
        .bind(&token.account)
        .bind(&token.resources)
        .bind(&permissions)
        .bind(token.restricted)
        .bind(now)
        .bind(token.expires_at)
        .bind(&sealed.ciphertext)
        .bind(&sealed.nonce)
        .bind(&sealed.wrapped_dek)
        .bind(&sealed.key_ref)
        .bind(sealed.enc_version)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(id)
    }

    /// The tracked tokens a query matches, never with the secret.
    ///
    /// # Errors
    /// Database failures.
    pub async fn issued_tokens(&self, query: &TrackedTokenQuery) -> CoreResult<Vec<TrackedToken>> {
        let states: Vec<String> = query.states.iter().map(|s| s.as_str().to_owned()).collect();
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let rows = sqlx::query_as::<_, TokenRow>(select_token!(
            "WHERE provider = $1 \
             AND ($2::text IS NULL OR holder = $2) \
             AND ($3::uuid IS NULL OR connection_id = $3) \
             AND ($4::text IS NULL OR EXISTS (SELECT 1 FROM unnest(resources) r WHERE lower(r) = lower($4))) \
             AND ($5::boolean IS NULL OR restricted = $5) \
             AND (cardinality($6::text[]) = 0 OR state = ANY($6)) \
             AND ($7 OR expires_at > $8) \
             ORDER BY issued_at, id"
        ))
            .bind(&query.provider)
            .bind(&query.holder)
            .bind(query.connection.map(|c| c.as_uuid()))
            .bind(&query.resource)
            .bind(query.restricted)
            .bind(&states)
            .bind(query.include_expired)
            .bind(self.0.clock.now())
            .fetch_all(&mut *tx)
            .await?;
        tx.rollback().await?;
        rows.into_iter().map(TokenRow::into_token).collect()
    }

    /// Requests the revocation of `ids` and attempts every due revocation among them.
    ///
    /// Live, unexpired rows move to `revoking` with `reason` (a row already `revoking` keeps its
    /// first reason). Then each `revoking` row of `ids` whose next attempt is due is tried.
    ///
    /// # Errors
    /// Database failures.
    pub async fn revoke_issued_tokens(
        &self,
        ids: &[Uuid],
        reason: RevokeReason,
    ) -> CoreResult<RevocationSummary> {
        if ids.is_empty() {
            return Ok(RevocationSummary::default());
        }
        let cx = self.system_cx();
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let requested = sqlx::query(
            "UPDATE integrations.issued_token SET state = 'revoking', revoke_requested_at = $2, \
             revoke_reason = $3, next_attempt_at = $2 \
             WHERE id = ANY($1) AND state = 'live' AND expires_at > $2",
        )
        .bind(ids)
        .bind(now)
        .bind(reason.as_str())
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        let due: Vec<Uuid> = {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
            let due = sqlx::query_scalar(
                "SELECT id FROM integrations.issued_token \
                 WHERE id = ANY($1) AND state = 'revoking' AND next_attempt_at <= $2 \
                 AND expires_at > $2 AND attempts < $3 ORDER BY id",
            )
            .bind(ids)
            .bind(self.0.clock.now())
            .bind(MAX_ATTEMPTS)
            .fetch_all(&mut *tx)
            .await?;
            tx.rollback().await?;
            due
        };
        let mut revoked = 0;
        for id in due {
            if self.attempt_revocation(&cx, id).await? == Attempt::Revoked {
                revoked += 1;
            }
        }
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let pending: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM integrations.issued_token WHERE id = ANY($1) AND state = 'revoking'",
        )
        .bind(ids)
        .fetch_one(&mut *tx)
        .await?;
        tx.rollback().await?;
        Ok(RevocationSummary {
            requested: usize::try_from(requested).unwrap_or(0),
            revoked,
            pending: usize::try_from(pending).unwrap_or(0),
        })
    }

    /// One revocation attempt of row `id`: settle it expired, or claim it, call the connector
    /// outside any transaction and settle the outcome with its audit entry.
    async fn attempt_revocation(&self, cx: &Ctx, id: Uuid) -> CoreResult<Attempt> {
        let now = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        // A token that expired before it was revoked is dead: no call.
        let expired: Option<ExpiredRow> =
            sqlx::query_as(
                "UPDATE integrations.issued_token SET state = 'expired', next_attempt_at = NULL, \
                 ciphertext = NULL, nonce = NULL, wrapped_dek = NULL, key_ref = NULL, enc_version = NULL \
                 WHERE id = $1 AND state = 'revoking' AND expires_at <= $2 \
                 RETURNING provider, holder, account, resources, revoke_reason, attempts",
            )
            .bind(id)
            .bind(now)
            .fetch_optional(&mut *tx)
            .await?;
        if let Some((provider, holder, account, resources, reason, attempts)) = expired {
            let facts = Facts {
                provider: &provider,
                holder: &holder,
                account: &account,
                resources: &resources,
                reason: reason.as_deref(),
            };
            audit_attempt(
                &mut tx,
                cx,
                &facts,
                AuditOutcome::Failed,
                attempts,
                Some("expired_unrevoked"),
            )
            .await?;
            tx.commit().await?;
            return Ok(Attempt::Expired);
        }
        let claimed: Option<Claimed> = sqlx::query_as(
            "UPDATE integrations.issued_token SET attempts = attempts + 1, next_attempt_at = $2 \
             WHERE id = $1 AND state = 'revoking' AND next_attempt_at <= $3 AND expires_at > $3 \
             AND attempts < $4 \
             RETURNING provider, connection_id, holder, account, resources, revoke_reason, attempts, \
             ciphertext, nonce, wrapped_dek, key_ref, enc_version",
        )
        .bind(id)
        .bind(plus_secs(now, CLAIM_SECS))
        .bind(now)
        .bind(MAX_ATTEMPTS)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some(row) = claimed else {
            return Ok(Attempt::Skipped);
        };
        let result = self.call_revoker(id, &row).await;
        let facts = Facts {
            provider: &row.provider,
            holder: &row.holder,
            account: &row.account,
            resources: &row.resources,
            reason: row.revoke_reason.as_deref(),
        };
        let settled_at = self.0.clock.now();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        match result {
            Ok(()) => {
                sqlx::query(
                    "UPDATE integrations.issued_token SET state = 'revoked', revoked_at = $2, \
                     next_attempt_at = NULL, last_error = NULL, \
                     ciphertext = NULL, nonce = NULL, wrapped_dek = NULL, key_ref = NULL, \
                     enc_version = NULL WHERE id = $1 AND state = 'revoking'",
                )
                .bind(id)
                .bind(settled_at)
                .execute(&mut *tx)
                .await?;
                audit_attempt(
                    &mut tx,
                    cx,
                    &facts,
                    AuditOutcome::Success,
                    row.attempts,
                    None,
                )
                .await?;
                tx.commit().await?;
                Ok(Attempt::Revoked)
            }
            Err(error) => {
                let code = error_code(&error);
                let next = after(settled_at, backoff(row.attempts, &error));
                sqlx::query(
                    "UPDATE integrations.issued_token SET last_error = $2, next_attempt_at = $3 \
                     WHERE id = $1 AND state = 'revoking'",
                )
                .bind(id)
                .bind(&code)
                .bind(next)
                .execute(&mut *tx)
                .await?;
                audit_attempt(
                    &mut tx,
                    cx,
                    &facts,
                    AuditOutcome::Failed,
                    row.attempts,
                    Some(&code),
                )
                .await?;
                tx.commit().await?;
                Ok(Attempt::Failed)
            }
        }
    }

    /// Opens the sealed token and asks the connector to revoke it. The error text of a failure
    /// is a code or a connector message, never the token.
    async fn call_revoker(&self, id: Uuid, row: &Claimed) -> Result<(), ConnectorError> {
        let sealed = Sealed {
            ciphertext: row.ciphertext.clone(),
            nonce: row.nonce.clone(),
            wrapped_dek: row.wrapped_dek.clone(),
            key_ref: row.key_ref.clone(),
            enc_version: row.enc_version,
        };
        let token = self
            .0
            .credentials
            .open_aux(LABEL, id, &sealed, "issued_token_revoke")
            .await
            .map_err(|error| {
                tracing::error!(%error, "integrations: opening an issued token failed");
                permanent("unseal_failed")
            })?;
        let revoker = self
            .connector(&row.provider)
            .and_then(|c| c.token_revoker())
            .ok_or_else(|| permanent("no_revoker"))?;
        // Revocation needs only the sealed token, the connection's metadata and the gate, so it
        // works for a disconnected (`revoked`) connection too: the issued token stays valid at
        // the provider. The context's token source fails for such a connection.
        let conn_cx = self
            .conn_ctx_by_id(ConnectionId::from_uuid(row.connection_id))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "integrations: loading the connection of an issued token failed");
                ConnectorError::Transient("connection lookup".to_owned())
            })?
            .ok_or_else(|| permanent("no_connection"))?;
        revoker.revoke_tracked(&conn_cx, &token).await
    }

    /// The job's work: settle expired rows, retry due revocations, sweep live restricted tokens
    /// for stale ones. Never deletes rows (retention is the privacy sweeper's).
    ///
    /// # Errors
    /// Database failures. A sweep that a connector fails is logged and skipped.
    pub async fn run_issued_tokens(&self) -> CoreResult<IssuedTokensRun> {
        let cx = self.system_cx();
        let mut run = IssuedTokensRun::default();
        let now = self.0.clock.now();

        // Live rows past expiry are dead: nothing to revoke, no audit.
        self.settle_live_expired(&cx, now).await?;
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let stuck: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM integrations.issued_token \
             WHERE state = 'revoking' AND expires_at <= $1 ORDER BY expires_at LIMIT $2",
        )
        .bind(now)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM integrations.issued_token \
             WHERE state = 'revoking' AND next_attempt_at <= $1 AND expires_at > $1 \
             AND attempts < $2 ORDER BY next_attempt_at LIMIT $3",
        )
        .bind(now)
        .bind(MAX_ATTEMPTS)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;

        for id in stuck.into_iter().chain(due) {
            match self.attempt_revocation(&cx, id).await? {
                Attempt::Expired => run.expired += 1,
                Attempt::Revoked => {
                    run.attempted += 1;
                    run.revoked += 1;
                }
                Attempt::Failed => run.attempted += 1,
                Attempt::Skipped => {}
            }
        }

        run.swept = self.sweep_stale(&cx).await?;
        Ok(run)
    }

    async fn settle_live_expired(&self, cx: &Ctx, now: Timestamp) -> CoreResult<u64> {
        let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
        let n = sqlx::query(
            "UPDATE integrations.issued_token SET state = 'expired', next_attempt_at = NULL, \
             ciphertext = NULL, nonce = NULL, wrapped_dek = NULL, key_ref = NULL, enc_version = NULL \
             WHERE state = 'live' AND expires_at <= $1",
        )
        .bind(now)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }

    /// For each connection with live restricted tokens, asks the connector which of them the
    /// provider's state made unsafe and revokes those. Returns how many it asked to revoke.
    async fn sweep_stale(&self, cx: &Ctx) -> CoreResult<usize> {
        let now = self.0.clock.now();
        let connections: Vec<(Uuid, String)> = {
            let mut tx = Tx::begin(&self.0.db, SCHEMA, cx).await?;
            let rows = sqlx::query_as(
                "SELECT DISTINCT connection_id, provider FROM integrations.issued_token \
                 WHERE restricted AND state = 'live' AND expires_at > $1 \
                 ORDER BY connection_id LIMIT $2",
            )
            .bind(now)
            .bind(BATCH)
            .fetch_all(&mut *tx)
            .await?;
            tx.rollback().await?;
            rows
        };
        let mut swept = 0;
        for (connection, provider) in connections {
            let Some(revoker) = self.connector(&provider).and_then(|c| c.token_revoker()) else {
                continue;
            };
            let connection = ConnectionId::from_uuid(connection);
            let live = self
                .issued_tokens(&TrackedTokenQuery {
                    provider: provider.clone(),
                    connection: Some(connection),
                    restricted: Some(true),
                    states: vec![TrackedTokenState::Live],
                    ..TrackedTokenQuery::default()
                })
                .await?;
            if live.is_empty() {
                continue;
            }
            let conn_cx = match self
                .find_connection(&provider, &ConnSelector::Id(connection))
                .await?
            {
                Some(row) => self.conn_ctx_for_row(&row)?,
                None => continue,
            };
            let stale = match revoker.stale_tracked(&conn_cx, &live).await {
                Ok(ids) => ids,
                Err(error) => {
                    tracing::warn!(%error, provider, "integrations: the issued-token sweep failed");
                    continue;
                }
            };
            let ids: Vec<Uuid> = stale
                .into_iter()
                .filter(|id| live.iter().any(|t| t.id == *id))
                .collect();
            if ids.is_empty() {
                continue;
            }
            swept += ids.len();
            self.revoke_issued_tokens(&ids, RevokeReason::RepositoryPublic)
                .await?;
        }
        Ok(swept)
    }

    /// Deletes final (`revoked`, `expired`) rows whose token expired before `before`. Returns the
    /// number deleted. Live and revoking rows are never touched.
    ///
    /// # Errors
    /// Database failures.
    pub async fn delete_final_issued_tokens(&self, before: Timestamp) -> CoreResult<u64> {
        let cx = self.system_cx();
        let mut tx = Tx::begin(&self.0.db, SCHEMA, &cx).await?;
        let n = sqlx::query(
            "DELETE FROM integrations.issued_token \
             WHERE state IN ('revoked', 'expired') AND expires_at < $1",
        )
        .bind(before)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok(n)
    }
}

fn permanent(code: &str) -> ConnectorError {
    ConnectorError::Permanent {
        code: code.to_owned(),
        message: code.to_owned(),
    }
}
