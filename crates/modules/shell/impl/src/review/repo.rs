//! Proposal storage and the only state-changing operation (D2, D4).
use crate::{ShellDeps, inbox::internal};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::refs::{HumanKey, Prefix};
use wrapt_core::time::Timestamp;
use wrapt_core::{Ctx, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch};
use wrapt_shell_api::events::{PROPOSAL_SUBMITTED, ProposalEventV1};
use wrapt_shell_api::*;

/// Durable proposal, including the operation fields used by the apply/recovery builders.
#[derive(Debug, Clone, sqlx::FromRow)]
#[allow(dead_code)]
pub(crate) struct Row {
    pub id: Uuid,
    pub number: i64,
    pub kind: String,
    pub class: String,
    #[sqlx(default)]
    pub history: Option<Value>,
    pub target_ref: Option<String>,
    pub target_id: Option<Uuid>,
    pub target_module: String,
    pub base_version: Option<Version>,
    pub payload: Value,
    pub rationale_md: Option<String>,
    pub sources: Value,
    pub confidence: Option<f32>,
    pub source_ref: String,
    pub source_id: Option<Uuid>,
    pub proposer: Value,
    pub created_by: Uuid,
    pub submitted: Value,
    pub idempotency_key: String,
    pub state: String,
    pub decided_by: Option<String>,
    pub decision: Option<Value>,
    pub guards: Option<Value>,
    pub policy_outcome: Option<Value>,
    pub test: bool,
    pub reviewers: Vec<Uuid>,
    pub applied: Option<Value>,
    pub error: Option<Value>,
    pub stale_at: Option<Timestamp>,
    pub expires_at: Timestamp,
    pub visibility: String,
    pub acl_principals: Vec<Uuid>,
    pub data_class: Option<String>,
    pub version: Version,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub fields: Vec<String>,
    pub field_classes: Vec<String>,
    pub edits: Option<Value>,
    pub validated: Option<Value>,
    pub op: Option<String>,
    pub op_actor: Option<Value>,
    pub attempt: i64,
    pub op_attempts: i64,
    pub last_attempt_at: Option<Timestamp>,
    pub project_id: Option<Uuid>,
}
fn decode<T: DeserializeOwned>(value: Value) -> Result<T, ShellError> {
    serde_json::from_value(value).map_err(internal)
}
impl Row {
    pub(crate) fn key(&self) -> Result<HumanKey, ShellError> {
        HumanKey::new(
            Prefix::new("PC"),
            u64::try_from(self.number).map_err(internal)?,
        )
        .map_err(internal)
    }
    pub(crate) fn state(&self) -> Result<ProposalState, ShellError> {
        self.state.parse().map_err(internal)
    }
    pub(crate) fn acl(&self) -> Result<Acl, ShellError> {
        Ok(Acl {
            visibility: wrapt_authz::Visibility::parse(&self.visibility)
                .ok_or_else(|| internal("bad visibility"))?,
            principals: self.acl_principals.clone(),
            data_class: self
                .data_class
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(internal)?,
        })
    }
    pub(crate) fn classes(&self) -> Result<Vec<DataClass>, ShellError> {
        self.field_classes
            .iter()
            .map(|c| c.parse().map_err(internal))
            .collect()
    }
    pub(crate) fn reviewable(&self) -> bool {
        self.state == "pending" && !self.test && self.decided_by.is_none() && self.op.is_none()
    }
    pub(crate) fn view(&self) -> Result<ProposalView, ShellError> {
        Ok(ProposalView {
            id: ProposalId::from_uuid(self.id),
            key: self.key()?,
            kind: self.kind.clone(),
            class: self.class.parse().map_err(internal)?,
            state: self.state()?,
            target: self
                .target_id
                .zip(self.target_ref.as_deref())
                .map(|(id, r)| {
                    Ok::<_, ShellError>(Target {
                        id,
                        reference: r.parse().map_err(internal)?,
                    })
                })
                .transpose()?,
            base_version: self.base_version,
            payload: self.payload.clone(),
            edits: self.edits.clone(),
            validated: self.validated.clone(),
            applied: self.applied.clone().map(decode).transpose()?,
            proposer: decode(self.proposer.clone())?,
            created_by: UserId::from_uuid(self.created_by),
        })
    }
    pub(crate) fn proposal(&self) -> Result<Proposal, ShellError> {
        let key = self.key()?;
        Ok(Proposal {
            id: ProposalId::from_uuid(self.id),
            reference: key.to_string().parse().map_err(internal)?,
            key,
            kind: self.kind.clone(),
            class: self.class.parse().map_err(internal)?,
            state: self.state()?,
            target_ref: self
                .target_ref
                .as_deref()
                .map(str::parse)
                .transpose()
                .map_err(internal)?,
            base_version: self.base_version,
            stale_at: self.stale_at,
            rationale_md: self.rationale_md.clone(),
            sources: Some(decode(self.sources.clone())?),
            confidence: self.confidence.map(f64::from),
            redacted: false,
            source_ref: self.source_ref.clone(),
            proposer: decode(self.proposer.clone())?,
            created_by: UserId::from_uuid(self.created_by),
            reviewers: self
                .reviewers
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
            decided_by: self.decided_by.clone(),
            decision: self.decision.clone().map(decode).transpose()?,
            policy_outcome: self.policy_outcome.clone(),
            applied: self.applied.clone().map(decode).transpose()?,
            error: self.error.clone().map(decode).transpose()?,
            op: self.op.clone(),
            test: self.test,
            expires_at: self.expires_at,
            version: self.version,
            created_at: self.created_at,
            updated_at: self.updated_at,
            diff: None,
            transitions: None,
            project_id: self.project_id,
        })
    }
}

/// The prevalidated pending draft, inserted in the caller's transaction.
pub(crate) struct New<'a> {
    pub id: Uuid,
    pub number: i64,
    pub class: ProposalClass,
    pub draft: &'a ProposalDraft,
    pub submitted: &'a Value,
    pub source: &'a str,
    pub source_id: Option<Uuid>,
    pub module: &'a str,
    pub target: Option<&'a Target>,
    pub acl: &'a Acl,
    pub validated: &'a Validated,
    pub payload: &'a Value,
    pub reviewers: &'a [UserId],
    pub expires: Timestamp,
    pub policy_outcome: Option<&'a Value>,
    pub guards: Option<&'a Value>,
    pub test: bool,
    pub project: Uuid,
}
pub(crate) async fn insert(tx: &mut Tx, cx: &Ctx, n: &New<'_>) -> Result<Row, ShellError> {
    sqlx::query_as(
        "INSERT INTO shell.proposal (id, number, kind, class, target_ref, target_id, \
         target_module, base_version, payload, rationale_md, sources, confidence, source_ref, \
         source_id, proposer, created_by, submitted, idempotency_key, state, reviewers, \
         expires_at, visibility, acl_principals, data_class, created_at, updated_at, fields, \
         field_classes, policy_outcome, guards, test, project_id) \
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12::double precision,$13,$14,$15,$16, \
                 $17,$18,'pending',$19,$20,$21,$22,$23,$24,$24,$25,$26,$27,$28,$29,$30) RETURNING *",
    )
    .bind(n.id)
    .bind(n.number)
    .bind(&n.draft.kind)
    .bind(n.class.as_str())
    .bind(n.target.map(|t| t.reference.to_string()))
    .bind(n.target.map(|t| t.id))
    .bind(n.module)
    .bind(n.validated.version)
    .bind(n.payload)
    .bind(&n.draft.rationale_md)
    .bind(serde_json::to_value(&n.draft.sources).map_err(internal)?)
    .bind(n.draft.confidence)
    .bind(n.source)
    .bind(n.source_id)
    .bind(serde_json::to_value(cx.actor()).map_err(internal)?)
    .bind(cx.actor().user_id().as_uuid())
    .bind(n.submitted)
    .bind(&n.draft.idempotency_key)
    .bind(n.reviewers.iter().map(UserId::as_uuid).collect::<Vec<_>>())
    .bind(n.expires)
    .bind(n.acl.visibility.as_str())
    .bind(&n.acl.principals)
    .bind(n.acl.data_class.map(DataClass::as_str))
    .bind(cx.now())
    .bind(&n.validated.fields)
    .bind(
        n.validated
            .field_classes
            .iter()
            .map(|c| c.as_str())
            .collect::<Vec<_>>(),
    )
    .bind(n.policy_outcome)
    .bind(n.guards)
    .bind(n.test)
    .bind(n.project)
    .fetch_one(&mut **tx)
    .await
    .map_err(internal)
}
#[allow(dead_code)]
pub(crate) async fn by_id(tx: &mut Tx, id: Uuid) -> Result<Row, ShellError> {
    sqlx::query_as("SELECT * FROM shell.proposal WHERE id=$1")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(internal)
}
/// Recovery and B authorize nothing; their lock must survive target deletion/access loss.
pub(crate) async fn lock_by_id(tx: &mut Tx, id: Uuid) -> Result<Row, ShellError> {
    sqlx::query_as("SELECT * FROM shell.proposal WHERE id=$1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut **tx)
        .await
        .map_err(internal)
}
pub(crate) async fn with_history(tx: &mut Tx, id: Uuid) -> Result<Row, ShellError> {
    sqlx::query_as("SELECT p.*, (SELECT coalesce(jsonb_agg(jsonb_build_object('seq',t.seq,'from',t.from_state,'to',t.to_state,'actor',t.actor,'at',t.at,'note',t.note) ORDER BY t.seq),'[]'::jsonb) FROM shell.proposal_transition t WHERE t.proposal_id=p.id) AS history FROM shell.proposal p WHERE p.id=$1")
        .bind(id).fetch_one(&mut **tx).await.map_err(internal)
}
pub(crate) async fn idempotent(
    tx: &mut Tx,
    cx: &Ctx,
    source: &str,
    key: &str,
) -> Result<Option<Row>, ShellError> {
    sqlx::query_as(
        "SELECT * FROM shell.proposal WHERE created_by=$1 AND source_ref=$2 AND idempotency_key=$3",
    )
    .bind(cx.actor().user_id().as_uuid())
    .bind(source)
    .bind(key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)
}

/// Serializes every edge with the row, increments its version and appends gap-free history.
/// A creation binds from its stored result in the same UPDATE as its applied state, so the
/// class/target CHECK is satisfied throughout the transition, including intermediate statements.
impl Row {
    /// Whether the last operation ended without anybody knowing whether it took effect.
    pub(crate) fn outcome_unknown(&self) -> bool {
        let error = self.error.as_ref();
        error.is_some_and(|e| e["code"] == super::attempt::OUTCOME_UNKNOWN)
    }
}

pub(crate) async fn transition(
    deps: &ShellDeps,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    from: ProposalState,
    to: ProposalState,
    note: Option<&str>,
) -> Result<Row, ShellError> {
    if !super::transitions::allowed(from, to) {
        return Err(ShellError::Conflict("transition is not allowed".into()));
    }
    let row: Row = sqlx::query_as(
        "UPDATE shell.proposal SET state=$3, version=version+1, updated_at=$4, \
         target_id=CASE WHEN class='entity_create' AND target_id IS NULL AND $3 IN ('applied','auto_applied') \
             THEN (applied->>'created_id')::uuid ELSE target_id END, \
         target_ref=CASE WHEN class='entity_create' AND target_id IS NULL AND $3 IN ('applied','auto_applied') \
             THEN applied->>'created_ref' ELSE target_ref END \
         WHERE id=$1 AND state=$2 RETURNING *",
    )
    .bind(id)
    .bind(from.as_str())
    .bind(to.as_str())
    .bind(cx.now())
    .fetch_optional(&mut **tx)
    .await
    .map_err(internal)?
    .ok_or_else(|| ShellError::Conflict("proposal state changed".into()))?;
    sqlx::query(
        "INSERT INTO shell.proposal_transition (proposal_id, seq, from_state, to_state, actor, at, note) \
         SELECT $1, coalesce(max(seq),0)+1, $2, $3, $4, $5, $6 \
         FROM shell.proposal_transition WHERE proposal_id=$1",
    )
    .bind(id)
    .bind(from.as_str())
    .bind(to.as_str())
    .bind(serde_json::to_value(cx.actor()).map_err(internal)?)
    .bind(cx.now())
    .bind(note)
    .execute(&mut **tx)
    .await
    .map_err(internal)?;
    deps.graph
        .update_entity(
            tx,
            id,
            EntityMetaPatch {
                chip_state: Some(Some(to.as_str().into())),
                ..Default::default()
            },
        )
        .await
        .map_err(internal)?;
    emit(deps, tx, &row, &format!("review.proposal.{}", to.as_str())).await?;
    Ok(row)
}

pub(crate) async fn emit(
    deps: &ShellDeps,
    tx: &mut Tx,
    row: &Row,
    event_type: &str,
) -> Result<(), ShellError> {
    let (id, reference, acl, project) = if let Some(id) = row.target_id {
        let entity = deps
            .graph
            .entity_acl_any(tx, &[id])
            .await
            .map_err(internal)?
            .remove(&id)
            .ok_or_else(|| internal("proposal target missing from graph"))?;
        // The target's current project: a moved target takes its proposals' events with it.
        let project = entity.project_id.or(row.project_id);
        (
            id,
            row.target_ref
                .as_deref()
                .ok_or_else(|| internal("target ref missing"))?
                .parse()
                .map_err(internal)?,
            entity.acl,
            project,
        )
    } else {
        (
            row.id,
            row.key()?.to_string().parse().map_err(internal)?,
            row.acl()?,
            row.project_id,
        )
    };
    let snapshot = AclSnapshot {
        project_id: project,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match acl.visibility {
            wrapt_authz::Visibility::Org => wrapt_events::Visibility::Org,
            wrapt_authz::Visibility::Restricted => wrapt_events::Visibility::Restricted,
        },
        principals: acl.principals,
        data_class: acl.data_class.map(|c| c.as_str().into()),
    };
    let payload = ProposalEventV1 {
        id: ProposalId::from_uuid(row.id),
        key: row.key()?,
        kind: row.kind.clone(),
        class: row.class.parse().map_err(internal)?,
        state: row.state()?,
        source_ref: row.source_ref.clone(),
        source_id: row.source_id,
        created_by: UserId::from_uuid(row.created_by),
        reviewers: row
            .reviewers
            .iter()
            .copied()
            .map(UserId::from_uuid)
            .collect(),
        decided_by: row.decided_by.clone(),
        reason_code: row
            .decision
            .as_ref()
            .and_then(|d| d.get("reason_code"))
            .filter(|v| !v.is_null())
            .cloned()
            .map(decode)
            .transpose()?,
    };
    let facets=json!({"class":row.class,"kind":row.kind,"target_ref":row.target_ref,"source_ref":row.source_ref,"test":row.test}).as_object().cloned().ok_or_else(||internal("invalid facets"))?;
    let draft = EventDraft::new(
        event_type,
        Subject {
            reference,
            id,
            version: None,
        },
        &payload,
        snapshot,
    )
    .map_err(internal)?
    .facets(facets);
    deps.events.emit(tx, draft).await.map_err(internal)?;
    Ok(())
}
pub(crate) async fn submitted(deps: &ShellDeps, tx: &mut Tx, row: &Row) -> Result<(), ShellError> {
    emit(deps, tx, row, PROPOSAL_SUBMITTED).await
}
