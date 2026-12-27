//! The service as other modules call it: [`PrivacyService`] (plan D9, D14). Tombstone and hold
//! checks are open to any caller inside the process (a member creating a CRM person triggers the
//! re-ingestion check); consent records are for the system and admins.

use async_trait::async_trait;
use serde_json::Value;
use uuid::Uuid;
use wrapt_authz::require_admin;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    Consent, ConsentDraft, ConsentPurpose, ConsentState, IdentifierKind, PrivacyError,
    PrivacyService,
};

use crate::error::PrivacyAdminError;
use crate::service::Privacy;
use crate::tombstone;

/// Emails are compared in lowercase everywhere (the normal form of `SubjectIdentifiers`).
fn normalize(kind: IdentifierKind, value: &str) -> String {
    let value = value.trim();
    match kind {
        IdentifierKind::Email => value.to_lowercase(),
        _ => value.to_owned(),
    }
}

fn consent_ref(subject_ref: &str) -> String {
    let s = subject_ref.trim();
    if s.contains('@') && !s.starts_with('@') {
        s.to_lowercase()
    } else {
        s.to_owned()
    }
}

fn unavailable(error: &PrivacyAdminError) -> PrivacyError {
    PrivacyError::Unavailable(error.to_string())
}

fn consent_allowed(cx: &Ctx) -> Result<(), PrivacyError> {
    require_admin(cx.principal()).map_err(|_| PrivacyError::Forbidden)
}

type ConsentRow = (
    Uuid,
    String,
    String,
    String,
    String,
    Value,
    Option<Uuid>,
    Timestamp,
);

#[async_trait]
impl PrivacyService for Privacy {
    async fn is_tombstoned(
        &self,
        _cx: &Ctx,
        kind: IdentifierKind,
        value: &str,
    ) -> Result<bool, PrivacyError> {
        let hash = tombstone::hash(&self.0.pepper, kind, &normalize(kind, value));
        let mut tx = self.lookup_tx().await.map_err(|e| unavailable(&e))?;
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM privacy.tombstone WHERE id_hash = $1)",
        )
        .bind(&hash[..])
        .fetch_one(&mut *tx)
        .await
        .map_err(|e| unavailable(&e.into()))?;
        Ok(found)
    }

    async fn held(&self, _cx: &Ctx, entity_ids: &[Uuid]) -> Result<Vec<Uuid>, PrivacyError> {
        if entity_ids.is_empty() {
            return Ok(Vec::new());
        }
        let holds = self.snapshot_holds().await.map_err(|e| unavailable(&e))?;
        Ok(holds.held_among(entity_ids))
    }

    async fn record_consent(&self, cx: &Ctx, draft: ConsentDraft) -> Result<Uuid, PrivacyError> {
        consent_allowed(cx)?;
        let subject = consent_ref(&draft.subject_ref);
        if subject.is_empty() || subject.chars().count() > 320 {
            return Err(PrivacyError::Invalid(
                "subject_ref must have 1 to 320 characters".to_owned(),
            ));
        }
        if draft.source.trim().is_empty() {
            return Err(PrivacyError::Invalid("source must not be empty".to_owned()));
        }
        let id = Uuid::now_v7();
        let evidence = if draft.evidence.is_null() {
            Value::Object(serde_json::Map::default())
        } else {
            draft.evidence
        };
        let mut tx = self.begin(cx).await.map_err(|e| unavailable(&e))?;
        let now = cx.now();
        let key = draft
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|k| !k.is_empty());
        // A repeated key stores nothing: the conflicting insert waits for the first writer, then
        // the existing row's id is read (read committed sees it).
        let inserted: Option<Uuid> = sqlx::query_scalar(
            "INSERT INTO privacy.consent (id, subject_ref, purpose, state, source, evidence, \
             recorded_by, recorded_at, created_at, idempotency_key) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $9) \
             ON CONFLICT (idempotency_key) WHERE idempotency_key IS NOT NULL DO NOTHING \
             RETURNING id",
        )
        .bind(id)
        .bind(subject)
        .bind(draft.purpose.as_str())
        .bind(draft.state.as_str())
        .bind(draft.source.trim())
        .bind(evidence)
        .bind(draft.recorded_by)
        .bind(now)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(|e| unavailable(&e.into()))?;
        let id = match (inserted, key) {
            (Some(id), _) => id,
            (None, Some(key)) => {
                sqlx::query_scalar("SELECT id FROM privacy.consent WHERE idempotency_key = $1")
                    .bind(key)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(|e| unavailable(&e.into()))?
            }
            (None, None) => id,
        };
        tx.commit().await.map_err(|e| unavailable(&e.into()))?;
        Ok(id)
    }

    async fn consents(&self, cx: &Ctx, subject_ref: &str) -> Result<Vec<Consent>, PrivacyError> {
        consent_allowed(cx)?;
        let mut tx = self.lookup_tx().await.map_err(|e| unavailable(&e))?;
        let rows: Vec<ConsentRow> = sqlx::query_as(
            "SELECT id, subject_ref, purpose, state, source, evidence, recorded_by, recorded_at \
             FROM privacy.consent WHERE subject_ref = $1 ORDER BY recorded_at DESC, id DESC",
        )
        .bind(consent_ref(subject_ref))
        .fetch_all(&mut *tx)
        .await
        .map_err(|e| unavailable(&e.into()))?;
        rows.into_iter()
            .map(
                |(id, subject_ref, purpose, state, source, evidence, recorded_by, recorded_at)| {
                    Ok(Consent {
                        id,
                        subject_ref,
                        purpose: ConsentPurpose::parse(&purpose)
                            .ok_or_else(|| PrivacyError::Invalid("stored purpose".to_owned()))?,
                        state: ConsentState::parse(&state)
                            .ok_or_else(|| PrivacyError::Invalid("stored state".to_owned()))?,
                        source,
                        evidence,
                        recorded_by,
                        recorded_at,
                    })
                },
            )
            .collect()
    }
}
