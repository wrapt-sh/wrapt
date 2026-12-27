//! The Revenue proposal kinds (plan DT7c D18, module author guide section 5): `revenue.mapping`
//! (link a Stripe customer to an account and/or a CRM company) and `revenue.mrr_override`
//! (correct a subscription's MRR). Both are creations without a target: `revenue.propose_change`
//! files them, the review queue holds them for a person, and approving one applies it through the
//! module's own services (the manual link of `manual.rs`, the MRR override of `config.rs`) as the
//! approving person.
//!
//! Whether a company key exists is checked as the system: an agent proposing a link need not
//! read the CRM, and the answer reveals nothing beyond the key's existence.
//!
//! Approvers are revenue admins: an org admin holding `dc:revenue`. The CRM exposes no account
//! owner lookup through `wrapt-crm-api`, so the owner of the company is not an approver (the
//! plan allows either; this is the fallback it names).
//!
//! Applying is idempotent: a mapping that is already in place writes nothing, and an override
//! carries the proposal's key in its evidence, so a second apply returns the first. That is why
//! `settle` can always answer `NotApplied` and leave the reconciler to run the apply again.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::Visibility;
use wrapt_core::principal::{DataClass, PrincipalKind};
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, ErrorCode, FieldError, HasErrorCode, Timestamp};
use wrapt_graph::{Acl, NewExternal, ResolveState};
use wrapt_revenue_api::{CreateMrrOverride, LinkCustomer, RevenueConfig, RevenueError};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField, Operation,
    PolicyFloor, ProposalAcl, ProposalClass, ProposalId, ProposalView, RevertCall, Reverted,
    SettleError, Settled, Validated,
};

use crate::access::{Need, authorize};
use crate::consumer::LateRevenue;
use crate::project::KeyScope;
use crate::service::Service;

/// Linking a Stripe customer to an account and/or a CRM company.
pub const KIND_MAPPING: &str = "revenue.mapping";
/// Correcting a subscription's MRR for a period.
pub const KIND_OVERRIDE: &str = "revenue.mrr_override";

const EVIDENCE_MAX: usize = 1900;
const REASON_MAX: usize = 500;

/// What a proposal asks for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Change {
    Mapping {
        source: String,
        customer_id: String,
        #[serde(default)]
        account_ref: Option<String>,
        #[serde(default)]
        company_key: Option<String>,
        evidence: String,
    },
    MrrOverride {
        source: String,
        subscription_id: String,
        mrr_cents: i64,
        #[serde(default)]
        currency: Option<String>,
        effective_from: Timestamp,
        #[serde(default)]
        effective_to: Option<Timestamp>,
        reason: String,
        #[serde(default)]
        evidence: Option<String>,
    },
}

fn invalid(pointer: &str, code: &str, message: &str) -> RevenueError {
    RevenueError::Invalid(vec![FieldError::new(pointer, code, message)])
}

fn blank(value: &str) -> bool {
    value.trim().is_empty()
}

fn company_key_ok(key: &str) -> bool {
    key.strip_prefix("C-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 12 && n.chars().all(|c| c.is_ascii_digit()))
}

impl Change {
    /// The change a tool call (or a stored payload) describes, checked for shape.
    pub(crate) fn parse(value: Value) -> Result<Self, RevenueError> {
        let change: Self = serde_json::from_value(value).map_err(|e| {
            invalid(
                "/",
                "invalid",
                &format!("The change is incomplete or malformed: {e}."),
            )
        })?;
        change.check()?;
        Ok(change)
    }

    /// The change from the tool's flat arguments.
    pub(crate) fn from_tool(
        args: &Map<String, Value>,
    ) -> Result<(&'static str, Self), RevenueError> {
        let change = Self::parse(Value::Object(args.clone()))?;
        Ok((change.proposal_kind(), change))
    }

    pub(crate) const fn proposal_kind(&self) -> &'static str {
        match self {
            Self::Mapping { .. } => KIND_MAPPING,
            Self::MrrOverride { .. } => KIND_OVERRIDE,
        }
    }

    /// The stored payload: the change itself.
    pub(crate) fn payload(&self) -> Value {
        serde_json::to_value(self).unwrap_or(Value::Null)
    }

    fn check(&self) -> Result<(), RevenueError> {
        match self {
            Self::Mapping {
                source,
                customer_id,
                account_ref,
                company_key,
                evidence,
            } => {
                if blank(source) {
                    return Err(invalid("/source", "required", "Name the source."));
                }
                if blank(customer_id) {
                    return Err(invalid(
                        "/customer_id",
                        "required",
                        "Name the Stripe customer.",
                    ));
                }
                if account_ref.is_none() && company_key.is_none() {
                    return Err(invalid(
                        "/",
                        "required",
                        "Give an account_ref, a company_key or both.",
                    ));
                }
                if let Some(account) = account_ref
                    && !crate::manual::account_ref_ok(account)
                {
                    return Err(invalid(
                        "/account_ref",
                        "invalid",
                        "An account reads namespace:account_id.",
                    ));
                }
                if let Some(key) = company_key
                    && !company_key_ok(key)
                {
                    return Err(invalid(
                        "/company_key",
                        "invalid",
                        "A company key reads C-12.",
                    ));
                }
                let n = evidence.trim().chars().count();
                if n == 0 || n > EVIDENCE_MAX {
                    return Err(invalid(
                        "/evidence",
                        "invalid_length",
                        "Evidence is required, up to 1900 characters.",
                    ));
                }
                Ok(())
            }
            Self::MrrOverride {
                source,
                subscription_id,
                mrr_cents,
                currency,
                effective_from,
                effective_to,
                reason,
                evidence,
            } => {
                if blank(source) {
                    return Err(invalid("/source", "required", "Name the source."));
                }
                if blank(subscription_id) {
                    return Err(invalid(
                        "/subscription_id",
                        "required",
                        "Name the Stripe subscription.",
                    ));
                }
                if *mrr_cents < 0 {
                    return Err(invalid("/mrr_cents", "negative", "Must be at least 0."));
                }
                if currency
                    .as_ref()
                    .is_some_and(|c| c.trim().chars().count() != 3)
                {
                    return Err(invalid(
                        "/currency",
                        "invalid_currency",
                        "Use a three-letter currency code.",
                    ));
                }
                if effective_to.is_some_and(|to| to <= *effective_from) {
                    return Err(invalid(
                        "/effective_to",
                        "before_start",
                        "Must be after effective_from.",
                    ));
                }
                let n = reason.trim().chars().count();
                if n == 0 || n > REASON_MAX {
                    return Err(invalid(
                        "/reason",
                        "invalid_length",
                        "A reason is required, up to 500 characters.",
                    ));
                }
                if evidence
                    .as_ref()
                    .is_some_and(|e| e.chars().count() > EVIDENCE_MAX)
                {
                    return Err(invalid(
                        "/evidence",
                        "invalid_length",
                        "Evidence is at most 1900 characters.",
                    ));
                }
                Ok(())
            }
        }
    }

    fn fields(&self) -> Vec<String> {
        let names: &[&str] = match self {
            Self::Mapping {
                account_ref,
                company_key,
                ..
            } => match (account_ref.is_some(), company_key.is_some()) {
                (true, true) => &["account_ref", "company_key"],
                (true, false) => &["account_ref"],
                _ => &["company_key"],
            },
            Self::MrrOverride { .. } => &["mrr_cents", "effective_from", "effective_to"],
        };
        names.iter().map(|n| (*n).to_owned()).collect()
    }
}

impl Service {
    /// The graph entity of a Stripe customer (`stripe:<warehouse id>:<customer>`, which is the
    /// source key for every source made before PJ8h and stays unambiguous for the others),
    /// registered on first use in the source's project (ADR-0112 "PJ8h notes"). The review queue relates an applied proposal to an entity, and Revenue's customers
    /// are the entities its proposals concern. The title carries no name: it is the source and
    /// the Stripe id, so erasing a customer leaves nothing personal in the graph.
    pub(crate) async fn customer_entity(
        &self,
        cx: &Ctx,
        source: &str,
        customer: &str,
    ) -> Result<(Uuid, Ref), RevenueError> {
        let found = self.source_for(cx, source, &KeyScope::visible(cx)).await?;
        let mut tx = self.begin(cx).await?;
        let project: Option<Uuid> =
            sqlx::query_scalar("SELECT project_id FROM revenue.source WHERE id = $1")
                .bind(found.link.id)
                .fetch_one(&mut *tx)
                .await
                .map_err(crate::service::unavailable)?;
        let _ = tx.rollback().await;
        let external =
            ExternalRef::new("stripe", &format!("{}:{customer}", found.link.warehouse_id))
                .map_err(|_| invalid("/customer_id", "invalid", "Not a usable customer id."))?;
        let reference = Ref::External(external.clone());
        for _ in 0..3 {
            let mut tx = self.begin_w(cx).await?;
            let found = self
                .deps
                .graph
                .resolve_one(&mut tx, cx.principal(), &reference)
                .await
                .map_err(crate::service::unavailable)?;
            if let (ResolveState::Active | ResolveState::Archived, Some(id)) =
                (found.state, found.id)
            {
                let _ = tx.rollback().await;
                return Ok((id, found.canonical_ref.unwrap_or(reference)));
            }
            let id = Uuid::now_v7();
            let made = self
                .deps
                .graph
                .register_external_in_project(
                    &mut tx,
                    NewExternal {
                        id,
                        external: external.clone(),
                        title: format!("{source} {customer}"),
                        chip_state: None,
                        acl: Acl {
                            visibility: Visibility::Org,
                            principals: Vec::new(),
                            data_class: Some(DataClass::Revenue),
                        },
                    },
                    project,
                )
                .await;
            match made {
                Ok(()) => {
                    tx.commit().await.map_err(crate::service::unavailable)?;
                    return Ok((id, reference));
                }
                // Another approval registered it first: read it again.
                Err(_) => {
                    let _ = tx.rollback().await;
                }
            }
        }
        Err(RevenueError::Unavailable)
    }
}

/// The marker an override carries in its evidence.
fn marker(view: &ProposalView) -> String {
    format!("(approved proposal {})", view.key)
}

// ------------------------------------------------------------------------------- handlers

/// The two Revenue proposal kinds over the module's late dependencies.
#[must_use]
pub fn apply_handlers(late: &LateRevenue) -> Vec<Arc<dyn ApplyHandler>> {
    [KIND_MAPPING, KIND_OVERRIDE]
        .into_iter()
        .map(|kind| {
            Arc::new(Handler {
                late: late.clone(),
                kind,
            }) as Arc<dyn ApplyHandler>
        })
        .collect()
}

struct Handler {
    late: LateRevenue,
    kind: &'static str,
}

fn refused(code: ErrorCode, message: impl Into<String>) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn unknown() -> ApplyError {
    ApplyError::Unknown("Revenue could not confirm the operation".into())
}

/// A certain refusal that names the reason (`overlapping_override`, `forbidden`, ...).
fn from_revenue(error: &RevenueError) -> ApplyError {
    match error {
        RevenueError::Unavailable => unknown(),
        RevenueError::Invalid(errors) => refused(
            ErrorCode::ValidationFailed,
            errors
                .iter()
                .map(|e| format!("{}: {}", e.pointer, e.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        RevenueError::VersionConflict => ApplyError::Conflict {
            current: json!({"reason": error.reason()}),
        },
        other => refused(other.error_code(), format!("{}: {other}", other.reason())),
    }
}

fn is_agent(cx: &Ctx) -> bool {
    cx.principal().kind == PrincipalKind::Agent || cx.principal().plugin_id.is_some()
}

impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .get()
            .map(|deps| crate::service(deps.clone()))
            .ok_or_else(unknown)
    }

    fn change(&self, view: &ProposalView) -> Result<Change, ApplyError> {
        let change = Change::parse(view.payload.clone()).map_err(|e| from_revenue(&e))?;
        if change.proposal_kind() != self.kind {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "the payload does not match the proposal kind",
            ));
        }
        Ok(change)
    }

    /// The proposer (an agent) needs the write grant and the class; a person who validates or
    /// applies is a revenue admin.
    fn authorize_validate(cx: &Ctx) -> Result<(), ApplyError> {
        let need = if is_agent(cx) {
            Need::Write
        } else {
            Need::Admin
        };
        authorize(cx.principal(), need).map_err(|e| from_revenue(&e))
    }

    fn authorize_apply(cx: &Ctx) -> Result<(), ApplyError> {
        if is_agent(cx) {
            return Err(refused(
                ErrorCode::Forbidden,
                "forbidden: an agent does not approve revenue changes",
            ));
        }
        authorize(cx.principal(), Need::Admin).map_err(|e| from_revenue(&e))
    }

    fn system(s: &Service) -> Ctx {
        Ctx::system("revenue.proposal", s.deps.clock.clone())
    }

    fn override_input(view: &ProposalView, change: &Change) -> Option<CreateMrrOverride> {
        let Change::MrrOverride {
            source,
            subscription_id,
            mrr_cents,
            currency,
            effective_from,
            effective_to,
            reason,
            evidence,
        } = change
        else {
            return None;
        };
        let marker = marker(view);
        let evidence = match evidence.as_deref().map(str::trim).filter(|e| !e.is_empty()) {
            Some(text) => format!("{text}\n{marker}"),
            None => marker,
        };
        Some(CreateMrrOverride {
            source: source.clone(),
            stripe_subscription_id: subscription_id.clone(),
            mrr_cents: *mrr_cents,
            currency: currency.clone(),
            effective_from: *effective_from,
            effective_to: *effective_to,
            reason: reason.clone(),
            evidence: Some(evidence),
        })
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        self.kind
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityCreate
    }

    /// A mapping or an override lands in the project of the source it names, authorized as a
    /// direct write (ADR-0112, Projects FU2); the shell decides while isolation is off.
    async fn destination_project(
        &self,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Option<Uuid>, ApplyError> {
        let change = self.change(view)?;
        let (Change::Mapping { source, .. } | Change::MrrOverride { source, .. }) = &change;
        self.service()?
            .source_destination(cx, source)
            .await
            .map_err(|e| from_revenue(&e))
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        if !s.enabled(cx) {
            return Err(refused(
                ErrorCode::ServiceUnavailable,
                "disabled: Revenue is turned off",
            ));
        }
        Self::authorize_validate(cx)?;
        if edits.is_some() {
            return Err(refused(
                ErrorCode::ValidationFailed,
                "a Revenue proposal cannot be edited; reject it and propose again",
            ));
        }
        let change = self.change(view)?;
        let mut current = Map::new();
        let system = Self::system(&s);
        match &change {
            Change::Mapping {
                source,
                customer_id,
                company_key,
                ..
            } => {
                if !s
                    .knows_customer(&system, source, customer_id)
                    .await
                    .map_err(|e| from_revenue(&e))?
                {
                    return Err(refused(ErrorCode::NotFound, "not_found: no such customer"));
                }
                if let Some(key) = company_key
                    && s.deps
                        .crm
                        .by_key(&system, key)
                        .await
                        .map_err(|e| from_revenue(&e))?
                        .is_none()
                {
                    return Err(refused(
                        ErrorCode::ValidationFailed,
                        "/company_key: No such CRM company.",
                    ));
                }
                if let Some(link) = s
                    .current_link(&system, source, customer_id)
                    .await
                    .map_err(|e| from_revenue(&e))?
                {
                    current.insert("account_ref".into(), json!(link.account_ref));
                    current.insert("company_key".into(), json!(link.company.map(|c| c.key)));
                }
            }
            Change::MrrOverride { .. } => {
                let input = Self::override_input(view, &change)
                    .ok_or_else(|| refused(ErrorCode::ValidationFailed, "not an override"))?;
                s.preflight_mrr_override(&system, input)
                    .await
                    .map_err(|e| from_revenue(&e))?;
            }
        }
        let fields = change.fields();
        Ok(Validated {
            version: None,
            field_classes: vec![DataClass::Revenue; fields.len()],
            fields,
            current,
            policy_floor: Some(PolicyFloor::Review),
            acl: Some(ProposalAcl {
                visibility: Visibility::Org,
                acl_principals: Vec::new(),
                data_class: Some(DataClass::Revenue),
            }),
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        if !s.enabled(cx) {
            return Err(refused(
                ErrorCode::ServiceUnavailable,
                "disabled: Revenue is turned off",
            ));
        }
        Self::authorize_apply(cx)?;
        let change = self.change(call.view)?;
        let now = s.deps.clock.now();
        match &change {
            Change::Mapping {
                source,
                customer_id,
                account_ref,
                company_key,
                ..
            } => {
                s.link_with(
                    cx,
                    source,
                    None,
                    customer_id,
                    LinkCustomer {
                        account_ref: account_ref.clone(),
                        company_key: company_key.clone(),
                    },
                    Some(call.view.key.to_string()),
                )
                .await
                .map_err(|e| from_revenue(&e))?;
                let (id, reference) = s
                    .customer_entity(cx, source, customer_id)
                    .await
                    .map_err(|e| from_revenue(&e))?;
                Ok(Applied {
                    version: None,
                    created_ref: Some(reference),
                    created_id: Some(id),
                    at: now,
                    inverse: json!({"source": source, "customer_id": customer_id}),
                })
            }
            Change::MrrOverride { source, .. } => {
                let input = Self::override_input(call.view, &change)
                    .ok_or_else(|| refused(ErrorCode::ValidationFailed, "not an override"))?;
                let made = s
                    .create_mrr_override_proposed(cx, input, &marker(call.view))
                    .await
                    .map_err(|e| from_revenue(&e))?;
                let (id, reference) = s
                    .customer_entity(cx, source, &made.stripe_customer_id)
                    .await
                    .map_err(|e| from_revenue(&e))?;
                Ok(Applied {
                    version: None,
                    created_ref: Some(reference),
                    created_id: Some(id),
                    at: now,
                    inverse: json!({"override": made.id}),
                })
            }
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        Self::authorize_apply(cx)?;
        let change = self.change(call.view)?;
        match &change {
            Change::Mapping {
                source,
                customer_id,
                ..
            } => s
                .revert_proposed_link(cx, source, customer_id, &call.view.key.to_string())
                .await
                .map_err(|e| from_revenue(&e))?,
            Change::MrrOverride { .. } => {
                let Some(id) = call
                    .applied
                    .inverse
                    .get("override")
                    .and_then(Value::as_str)
                    .and_then(|id| id.parse::<Uuid>().ok())
                else {
                    return Err(refused(
                        ErrorCode::ValidationFailed,
                        "no override was recorded",
                    ));
                };
                match s.delete_mrr_override(cx, id, None).await {
                    // Already removed by a person: the effect is gone.
                    Ok(()) | Err(RevenueError::NotFound) => {}
                    Err(e) => return Err(from_revenue(&e)),
                }
            }
        }
        Ok(Reverted {
            version: None,
            at: s.deps.clock.now(),
        })
    }

    async fn settle(
        &self,
        _proposal_id: ProposalId,
        _op: Operation,
        _through: Attempt,
    ) -> Result<Settled, SettleError> {
        // Applying and reverting are idempotent, so an unconfirmed operation is simply run again.
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        let change = self.change(view)?;
        let system = Self::system(&s);
        let field = |label: &str, value: Value, ty: &str| DiffField {
            label: label.into(),
            value,
            value_type: ty.into(),
        };
        match &change {
            Change::Mapping {
                source,
                customer_id,
                account_ref,
                company_key,
                evidence,
            } => {
                let name = s.customer_label(cx, source, customer_id).await;
                let mut fields = vec![
                    field(
                        "Customer",
                        json!(name.unwrap_or_else(|| customer_id.clone())),
                        "text",
                    ),
                    field("Source", json!(source), "text"),
                ];
                if let Some(account) = account_ref {
                    fields.push(field("Account", json!(account), "text"));
                }
                if let Some(key) = company_key {
                    let chip = s.company_chip(cx, key).await;
                    fields.push(field(
                        "CRM company",
                        json!(format!("{} · {}", chip.key, chip.name)),
                        "text",
                    ));
                }
                fields.push(field("Evidence", json!(evidence), "text"));
                Ok(DiffDoc::EntityCreate {
                    entity_kind: "customer link".into(),
                    fields,
                })
            }
            Change::MrrOverride {
                source,
                subscription_id,
                mrr_cents,
                currency,
                effective_from,
                effective_to,
                reason,
                evidence,
            } => {
                let customer = s
                    .subscription_customer_name(&system, source, subscription_id)
                    .await;
                let amount = format!(
                    "{}.{:02}{}",
                    mrr_cents / 100,
                    mrr_cents % 100,
                    currency
                        .as_deref()
                        .map(|c| format!(" {}", c.trim().to_ascii_uppercase()))
                        .unwrap_or_default()
                );
                let mut fields = vec![
                    field("Customer", json!(customer), "text"),
                    field("Subscription", json!(subscription_id), "text"),
                    field("MRR per month", json!(amount), "money"),
                    field("Effective from", json!(effective_from), "date"),
                    field(
                        "Effective to",
                        effective_to.map_or_else(|| json!("open-ended"), |t| json!(t)),
                        "date",
                    ),
                    field("Reason", json!(reason), "text"),
                ];
                if let Some(evidence) = evidence.as_deref().filter(|e| !e.trim().is_empty()) {
                    fields.push(field("Evidence", json!(evidence), "text"));
                }
                Ok(DiffDoc::EntityCreate {
                    entity_kind: "MRR override".into(),
                    fields,
                })
            }
        }
    }
}
