//! Field provenance (CC4 D4, CRM-FR-11): every write of a core or custom field upserts its
//! `field_source` row in the writing transaction. Callers name the changed keys; the source is
//! derived from the acting context unless a producer supplies one (loop evidence, proposals).

use std::collections::BTreeMap;

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{Actor, Ctx, actor::AgentKind};
use wrapt_crm_api::{FieldValue, Provenance, SourceKind};
use wrapt_db::Tx;

use super::{Failure, unavailable};

#[allow(clippy::cast_possible_truncation)]
fn single(c: Option<f64>) -> Option<f32> {
    c.map(|c| c as f32)
}

/// Where a written value came from.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Source {
    pub(crate) kind: SourceKind,
    pub(crate) source_ref: Option<String>,
    pub(crate) confidence: Option<f64>,
    pub(crate) evidence: Option<Value>,
    pub(crate) proposal_ref: Option<String>,
}

impl Source {
    /// The source of a write made in `cx`: a person or a thread agent is `user` (the applying
    /// actor names the agent and its thread), a loop run is `loop` with the run as `source_ref`,
    /// the platform and integrations are `system`.
    pub(crate) fn of(cx: &Ctx) -> Self {
        Self::of_actor(cx.actor())
    }

    /// The source of a write made by `actor`.
    pub(crate) fn of_actor(actor: &Actor) -> Self {
        let (kind, source_ref) = match actor {
            Actor::User { .. } => (SourceKind::User, None),
            Actor::Agent { agent, .. } => match agent.kind {
                // An Ask turn never writes (deny-all policies, ADR-0129); it reads for the person.
                AgentKind::Thread | AgentKind::Ask => (SourceKind::User, None),
                AgentKind::LoopRun => (SourceKind::Loop, Some(agent.reference.to_string())),
            },
            Actor::Integration { .. } | Actor::System { .. } => (SourceKind::System, None),
        };
        Self {
            kind,
            source_ref,
            confidence: None,
            evidence: None,
            proposal_ref: None,
        }
    }

    /// Adds the producer's evidence and confidence (loop runs and proposals).
    #[must_use]
    pub(crate) fn with_evidence(
        mut self,
        evidence: Option<Value>,
        confidence: Option<f64>,
    ) -> Self {
        self.evidence = evidence;
        self.confidence = confidence;
        self
    }
}

/// Whether a changed key is a tracked field: a core field name or `custom.<key>`.
pub(crate) fn tracked(key: &str) -> bool {
    key.starts_with("custom.")
        || matches!(
            key,
            "name"
                | "website"
                | "owner_id"
                | "source"
                | "relationship"
                | "status"
                | "stage"
                | "full_name"
                | "phone"
                | "linkedin_url"
                | "title"
                | "emails"
                | "value_cents"
                | "price_id"
                | "quantity"
        )
}

/// Upserts the source of every key in `keys` that is a tracked field.
pub(crate) async fn record<'a>(
    tx: &mut Tx,
    cx: &Ctx,
    entity: Uuid,
    keys: impl IntoIterator<Item = &'a str>,
    source: &Source,
) -> Result<(), Failure> {
    let applied_by = serde_json::to_value(cx.actor()).map_err(unavailable)?;
    for key in keys {
        if !tracked(key) {
            continue;
        }
        sqlx::query(
            "INSERT INTO crm.field_source (entity_id, field_key, source_kind, source_ref, confidence, \
             evidence, observed_at, applied_at, applied_by, proposal_ref) \
             VALUES ($1,$2,$3,$4,$5,$6,NULL,$7,$8,$9) \
             ON CONFLICT (entity_id, field_key) DO UPDATE SET source_kind=EXCLUDED.source_kind, \
             source_ref=EXCLUDED.source_ref, confidence=EXCLUDED.confidence, evidence=EXCLUDED.evidence, \
             applied_at=EXCLUDED.applied_at, applied_by=EXCLUDED.applied_by, \
             proposal_ref=EXCLUDED.proposal_ref",
        )
        .bind(entity)
        .bind(key)
        .bind(source.kind.as_str())
        .bind(&source.source_ref)
        .bind(single(source.confidence))
        .bind(&source.evidence)
        .bind(cx.now())
        .bind(&applied_by)
        .bind(&source.proposal_ref)
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Drops the source of a field whose value was removed.
pub(crate) async fn forget<'a>(
    tx: &mut Tx,
    entity: Uuid,
    keys: impl IntoIterator<Item = &'a str>,
) -> Result<(), Failure> {
    let keys: Vec<&str> = keys.into_iter().collect();
    if keys.is_empty() {
        return Ok(());
    }
    sqlx::query("DELETE FROM crm.field_source WHERE entity_id = $1 AND field_key = ANY($2)")
        .bind(entity)
        .bind(&keys)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// The sources of an entity's fields.
pub(crate) async fn load(
    tx: &mut Tx,
    entity: Uuid,
) -> Result<BTreeMap<String, Provenance>, Failure> {
    let rows = sqlx::query(
        "SELECT field_key, source_kind, source_ref, confidence, applied_at, applied_by, proposal_ref \
         FROM crm.field_source WHERE entity_id = $1 ORDER BY field_key",
    )
    .bind(entity)
    .fetch_all(&mut **tx)
    .await?;
    let mut out = BTreeMap::new();
    for row in rows {
        let kind: String = row.try_get("source_kind")?;
        let applied_by: Value = row.try_get("applied_by")?;
        let confidence: Option<f32> = row.try_get("confidence")?;
        out.insert(
            row.try_get::<String, _>("field_key")?,
            Provenance {
                kind: SourceKind::parse(&kind).ok_or_else(|| unavailable("source kind"))?,
                source_ref: row.try_get("source_ref")?,
                applied_at: row.try_get("applied_at")?,
                applied_by: serde_json::from_value(applied_by).map_err(unavailable)?,
                // `real` columns hold single precision; 0.9 must come back as 0.9.
                confidence: confidence.map(|c| (f64::from(c) * 10_000.0).round() / 10_000.0),
                proposal_ref: row.try_get("proposal_ref")?,
            },
        );
    }
    Ok(out)
}

/// `{value, source}` per tracked field that has a source row; `value_of` reads the entity's
/// current value of a key.
pub(crate) fn fields(
    sources: BTreeMap<String, Provenance>,
    value_of: impl Fn(&str) -> Value,
) -> BTreeMap<String, FieldValue> {
    sources
        .into_iter()
        .map(|(key, source)| {
            let value = value_of(&key);
            (
                key,
                FieldValue {
                    value,
                    source: Some(source),
                },
            )
        })
        .collect()
}

/// Splits a change set into the keys whose value was set (`.0`) and removed (`.1`, custom keys
/// that became null); both lists hold tracked fields only.
pub(crate) fn split(
    changes: &BTreeMap<String, wrapt_crm_api::FieldChange>,
) -> (Vec<String>, Vec<String>) {
    let mut set = Vec::new();
    let mut removed = Vec::new();
    for (key, change) in changes {
        if !tracked(key) {
            continue;
        }
        if key.starts_with("custom.") && change.to.is_null() {
            removed.push(key.clone());
        } else {
            set.push(key.clone());
        }
    }
    (set, removed)
}

/// Records the sources of a change set: set keys are upserted, removed custom keys forgotten.
pub(crate) async fn apply(
    tx: &mut Tx,
    cx: &Ctx,
    entity: Uuid,
    changes: &BTreeMap<String, wrapt_crm_api::FieldChange>,
    source: &Source,
) -> Result<(), Failure> {
    let (set, removed) = split(changes);
    forget(tx, entity, removed.iter().map(String::as_str)).await?;
    record(tx, cx, entity, set.iter().map(String::as_str), source).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;
    use wrapt_core::Ctx;
    use wrapt_testkit::{TestDb, manual_clock};

    use super::*;
    use crate::SCHEMA;

    #[tokio::test]
    async fn a_producer_supplies_evidence_confidence_and_a_proposal() {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let cx = Ctx::system(
            "crm.provenance.tests",
            Arc::<wrapt_core::time::ManualClock>::clone(&clock),
        );
        let entity = Uuid::now_v7();
        let source = Source {
            kind: SourceKind::Loop,
            source_ref: Some("L-3/run-42".into()),
            confidence: None,
            evidence: None,
            proposal_ref: Some("PC-7".into()),
        }
        .with_evidence(
            Some(json!([{"url": "https://source.example/page", "quote": "60 seats"}])),
            Some(0.9),
        );
        let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
        record(
            &mut tx,
            &cx,
            entity,
            ["custom.seats", "name", "not_a_field"],
            &source,
        )
        .await
        .unwrap();
        // A second write replaces the row of the same field.
        let system = Source::of(&cx);
        record(&mut tx, &cx, entity, ["name"], &system)
            .await
            .unwrap();
        let loaded = load(&mut tx, entity).await.unwrap();
        tx.commit().await.unwrap();
        assert_eq!(
            loaded.keys().map(String::as_str).collect::<Vec<_>>(),
            ["custom.seats", "name"]
        );
        let dev = &loaded["custom.seats"];
        assert_eq!(dev.kind, SourceKind::Loop);
        assert_eq!(dev.source_ref.as_deref(), Some("L-3/run-42"));
        assert_eq!(dev.confidence, Some(0.9));
        assert_eq!(dev.proposal_ref.as_deref(), Some("PC-7"));
        assert_eq!(loaded["name"].kind, SourceKind::System);
        assert_eq!(loaded["name"].confidence, None);
        // The evidence is stored but is not part of the reader DTO.
        let evidence: Value = sqlx::query_scalar(
            "SELECT evidence FROM crm.field_source WHERE entity_id = $1 AND field_key = 'custom.seats'",
        )
        .bind(entity)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(evidence[0]["quote"], json!("60 seats"));
    }
}
