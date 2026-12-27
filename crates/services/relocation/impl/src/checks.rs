//! What the checks before a move keep on the attempt (plan D7, D13): the target's sign-in facts,
//! the provider tests at the new address and the administrator's decisions about open host
//! threads. Everything here belongs to an attempt in `draft` (or, for the decisions, until the
//! freeze); people, providers and threads are plain ids and keys, this schema has no foreign key
//! into another module.

use std::collections::BTreeMap;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_relocation_api::ThreadDecision;
use wrapt_relocation_api::protocol::TargetFactsV1;

use crate::crypto::{Sealed, Sealer, b64_decode, b64_encode, sha256};
use crate::{RelocationError, SCHEMA};

/// How long a started provider test may take before its state is no longer accepted.
pub const PROVIDER_TEST_SECS: i64 = 600; // the interval in `pending_provider_test`

/// The one open attempt, when it is a draft.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftAttempt {
    /// The attempt.
    pub id: Uuid,
    /// The target's origin, pinned from its authenticated hello answer.
    pub target_origin: Option<String>,
    /// What the target said about its sign-in configuration.
    pub target_facts: Option<TargetFactsV1>,
}

/// The open attempt if it is in `draft`; `None` for no attempt or one that has started.
///
/// # Errors
/// A database failure.
pub async fn draft_attempt(
    db: &wrapt_db::Db,
    cx: &Ctx,
) -> Result<Option<DraftAttempt>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let row = sqlx::query(
        "SELECT id, target_origin, target_facts FROM relocation.attempt
         WHERE state = 'draft'",
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some(row) = row else { return Ok(None) };
    let facts: Option<serde_json::Value> = row.try_get("target_facts")?;
    Ok(Some(DraftAttempt {
        id: row.try_get("id")?,
        target_origin: row.try_get("target_origin")?,
        target_facts: facts
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| RelocationError::Invalid("the target's facts are unreadable".into()))?,
    }))
}

/// The providers that passed the test at `origin` in this attempt.
///
/// # Errors
/// A database failure.
pub async fn passed_providers(
    db: &wrapt_db::Db,
    cx: &Ctx,
    attempt: Uuid,
    origin: &str,
) -> Result<Vec<Uuid>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let ids = sqlx::query_scalar(
        "SELECT provider_id FROM relocation.provider_test
         WHERE attempt_id = $1 AND origin = $2 AND status = 'passed'",
    )
    .bind(attempt)
    .bind(origin)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(ids)
}

/// A provider test that was started and has not been answered.
#[derive(Clone)]
pub struct PendingProviderTest {
    /// The row.
    pub id: Uuid,
    /// The attempt.
    pub attempt_id: Uuid,
    /// The provider.
    pub provider_id: Uuid,
    /// The target origin the test is for.
    pub origin: String,
    /// The PKCE verifier (secret).
    pub verifier: String,
}

impl std::fmt::Debug for PendingProviderTest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PendingProviderTest")
            .field("id", &self.id)
            .field("provider_id", &self.provider_id)
            .field("origin", &self.origin)
            .finish_non_exhaustive()
    }
}

/// A provider test being started.
#[derive(Debug, Clone, Copy)]
pub struct NewProviderTest<'a> {
    /// The attempt.
    pub attempt: Uuid,
    /// The provider.
    pub provider: Uuid,
    /// The target origin the test is for.
    pub origin: &'a str,
    /// The OIDC `state` (only its hash is kept).
    pub state: &'a str,
    /// The PKCE verifier (kept sealed).
    pub verifier: &'a str,
}

/// Records a started test for `(attempt, provider, origin)`: the hash of the OIDC `state` and the
/// PKCE verifier sealed under the seal key. A new start replaces the earlier one.
///
/// # Errors
/// A database or crypto failure.
pub async fn begin_provider_test(
    db: &wrapt_db::Db,
    cx: &Ctx,
    sealer: &Sealer,
    test: &NewProviderTest<'_>,
) -> Result<(), RelocationError> {
    let id = Uuid::now_v7();
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let sealed = sealer
        .seal(
            "provider_test",
            "relocation.provider_test",
            &id.to_string(),
            test.verifier.as_bytes(),
        )
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    // The row of an earlier start keeps its id (the AAD of its sealed verifier): replace it whole.
    sqlx::query(
        "DELETE FROM relocation.provider_test
         WHERE attempt_id = $1 AND provider_id = $2 AND origin = $3",
    )
    .bind(test.attempt)
    .bind(test.provider)
    .bind(test.origin)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO relocation.provider_test
             (id, attempt_id, provider_id, origin, status, state_hash, verifier_sealed,
              verifier_nonce, started_at)
         VALUES ($1, $2, $3, $4, 'pending', $5, $6, $7, $8)",
    )
    .bind(id)
    .bind(test.attempt)
    .bind(test.provider)
    .bind(test.origin)
    .bind(sha256(test.state.as_bytes()).as_slice())
    .bind(&sealed.ciphertext)
    .bind(&sealed.nonce)
    .bind(cx.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The pending test whose `state` this is, if it was started less than ten minutes ago.
///
/// # Errors
/// A database or crypto failure.
pub async fn pending_provider_test(
    db: &wrapt_db::Db,
    cx: &Ctx,
    sealer: &Sealer,
    state: &str,
) -> Result<Option<PendingProviderTest>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let row = sqlx::query(
        "SELECT id, attempt_id, provider_id, origin, verifier_sealed, verifier_nonce
         FROM relocation.provider_test
         WHERE state_hash = $1 AND status = 'pending'
           AND started_at > $2 - interval '600 seconds'",
    )
    .bind(sha256(state.as_bytes()).as_slice())
    .bind(cx.now())
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some(row) = row else { return Ok(None) };
    let id: Uuid = row.try_get("id")?;
    let sealed = Sealed {
        ciphertext: row
            .try_get::<Option<Vec<u8>>, _>("verifier_sealed")?
            .unwrap_or_default(),
        nonce: row
            .try_get::<Option<Vec<u8>>, _>("verifier_nonce")?
            .unwrap_or_default(),
    };
    let verifier = sealer
        .open(
            "provider_test",
            "relocation.provider_test",
            &id.to_string(),
            &sealed,
        )
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    Ok(Some(PendingProviderTest {
        id,
        attempt_id: row.try_get("attempt_id")?,
        provider_id: row.try_get("provider_id")?,
        origin: row.try_get("origin")?,
        verifier: String::from_utf8(verifier)
            .map_err(|_| RelocationError::Invalid("the verifier is unreadable".into()))?,
    }))
}

/// Settles a test: `passed` or `failed` with a closed reason, and drops the sealed verifier. A
/// test that is no longer pending is left as it is (a replayed callback changes nothing).
/// Returns whether this call settled it.
///
/// # Errors
/// A database failure.
pub async fn finish_provider_test(
    db: &wrapt_db::Db,
    cx: &Ctx,
    id: Uuid,
    passed: bool,
    detail: Option<&str>,
) -> Result<bool, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let done = sqlx::query(
        "UPDATE relocation.provider_test
         SET status = $2, detail = $3, tested_at = $4,
             verifier_sealed = NULL, verifier_nonce = NULL
         WHERE id = $1 AND status = 'pending'",
    )
    .bind(id)
    .bind(if passed { "passed" } else { "failed" })
    .bind(detail)
    .bind(cx.now())
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    Ok(done == 1)
}

/// The recorded state of the test of `(attempt, provider, origin)`: `pending`, `passed` or
/// `failed`, with its reason.
///
/// # Errors
/// A database failure.
pub async fn provider_test_status(
    db: &wrapt_db::Db,
    cx: &Ctx,
    attempt: Uuid,
    provider: Uuid,
    origin: &str,
) -> Result<Option<(String, Option<String>)>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let row = sqlx::query_as(
        "SELECT status, detail FROM relocation.provider_test
         WHERE attempt_id = $1 AND provider_id = $2 AND origin = $3",
    )
    .bind(attempt)
    .bind(provider)
    .bind(origin)
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(row)
}

/// The decisions of the administrator about open host threads, by thread key.
///
/// # Errors
/// A database failure.
pub async fn thread_decisions(
    db: &wrapt_db::Db,
    cx: &Ctx,
    attempt: Uuid,
) -> Result<BTreeMap<String, ThreadDecision>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT thread_key, decision FROM relocation.thread_decision WHERE attempt_id = $1",
    )
    .bind(attempt)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(rows
        .into_iter()
        .filter_map(|(key, d)| ThreadDecision::parse(&d).map(|d| (key, d)))
        .collect())
}

/// Records (or changes) the decision about thread `key`.
///
/// # Errors
/// A database failure.
pub async fn decide_thread(
    db: &wrapt_db::Db,
    cx: &Ctx,
    attempt: Uuid,
    key: &str,
    decision: ThreadDecision,
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    sqlx::query(
        "INSERT INTO relocation.thread_decision (attempt_id, thread_key, decision, decided_by, decided_at)
         VALUES ($1, $2, $3, $4, $5)
         ON CONFLICT (attempt_id, thread_key)
         DO UPDATE SET decision = EXCLUDED.decision, decided_by = EXCLUDED.decided_by,
                       decided_at = EXCLUDED.decided_at",
    )
    .bind(attempt)
    .bind(key)
    .bind(decision.as_str())
    .bind(cx.principal().user_id.as_uuid())
    .bind(cx.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The keys of the threads decided `end` on the open attempt, whatever state it is in (the
/// freeze ends them).
///
/// # Errors
/// A database failure.
pub async fn threads_to_end(db: &wrapt_db::Db, cx: &Ctx) -> Result<Vec<String>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let keys = sqlx::query_scalar(
        "SELECT d.thread_key FROM relocation.thread_decision d
         JOIN relocation.attempt a ON a.id = d.attempt_id
         WHERE d.decision = 'end' AND a.state NOT IN ('moved', 'cancelled')
         ORDER BY d.thread_key",
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(keys)
}

/// `request.sealed_verifier` for a test the target finishes (plan D7): the PKCE verifier
/// encrypted under the session's `k_wrap` with the `state` as associated data.
///
/// # Errors
/// A crypto failure.
pub fn provider_test_request(
    k_wrap: &crate::crypto::Key32,
    slug: &str,
    state: &str,
    verifier: &str,
) -> Result<wrapt_relocation_api::protocol::ProviderTestRequestV1, RelocationError> {
    let sealed =
        crate::crypto::seal_to_peer(k_wrap, &provider_test_aad(state), verifier.as_bytes())
            .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    Ok(wrapt_relocation_api::protocol::ProviderTestRequestV1 {
        provider_slug: slug.to_owned(),
        state: state.to_owned(),
        sealed_verifier: b64_encode(&sealed),
    })
}

/// Opens the verifier of a [`provider_test_request`] (the target's side).
///
/// # Errors
/// [`RelocationError::Invalid`] for a wrong key, state or a changed byte.
pub fn open_provider_test_verifier(
    k_wrap: &crate::crypto::Key32,
    request: &wrapt_relocation_api::protocol::ProviderTestRequestV1,
) -> Result<String, RelocationError> {
    let sealed = b64_decode(&request.sealed_verifier)
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    let plain = crate::crypto::open_from_peer(k_wrap, &provider_test_aad(&request.state), &sealed)
        .map_err(|e| RelocationError::Invalid(e.to_string()))?;
    String::from_utf8(plain)
        .map_err(|_| RelocationError::Invalid("the verifier is unreadable".into()))
}

fn provider_test_aad(state: &str) -> Vec<u8> {
    format!("wrapt-move.v1/provider-test/{state}").into_bytes()
}

/// What the attempt holds for a bundle's manifest (plan D4): the queues the freeze paused and the
/// target the attempt is connected to.
#[derive(Debug, Clone)]
pub struct AttemptExportInputs {
    /// The queues the move paused.
    pub queues_paused_by_move: Vec<String>,
    /// The target's origin, once connected.
    pub target_origin: Option<String>,
    /// What the target said about its sign-in configuration.
    pub target_facts: Option<TargetFactsV1>,
}

/// Reads [`AttemptExportInputs`] of `attempt`, in any state.
///
/// # Errors
/// [`RelocationError::Invalid`] for an unknown attempt; a database failure.
pub async fn attempt_export_inputs(
    db: &wrapt_db::Db,
    cx: &Ctx,
    attempt: Uuid,
) -> Result<AttemptExportInputs, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let row = sqlx::query(
        "SELECT queues_paused_by_move, target_origin, target_facts \
         FROM relocation.attempt WHERE id = $1",
    )
    .bind(attempt)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| RelocationError::Invalid("no such attempt".into()))?;
    tx.rollback().await?;
    let facts: Option<serde_json::Value> = row.try_get("target_facts")?;
    Ok(AttemptExportInputs {
        queues_paused_by_move: row.try_get("queues_paused_by_move")?,
        target_origin: row.try_get("target_origin")?,
        target_facts: facts
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| RelocationError::Invalid("the target's facts are unreadable".into()))?,
    })
}
