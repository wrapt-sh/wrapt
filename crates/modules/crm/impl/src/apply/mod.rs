//! The CRM's proposal handlers (CC4 D16, module author guide section 5): `crm.field`,
//! `crm.deal_close`, `crm.create` and `crm.merge` (CC6 D11). Each applies through the module's own service functions in
//! one transaction that also holds the ledger row, authorizes every field with the calling
//! context, and answers `Stale` and `Conflict` on versions. Every `validate` holds a loop run's
//! proposal for review whatever its grant says.

mod entity;
mod ledger;

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use futures_core::future::BoxFuture;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::{Action, Visibility};
use wrapt_core::actor::AgentKind;
use wrapt_core::principal::DataClass;
use wrapt_core::{Actor, Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_crm_api::{
    AddContact, CloseDeal, CloseOutcome, CreateCompany, CrmError, DealSurvivor, MergeCompany,
    MergePerson, MergeSide, NewCompanyDeal, Origin, PersonRef, ReopenDeal,
};
use wrapt_db::Tx;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField, DiffRow, DiffSource,
    DiffValueType, Operation, PolicyFloor, ProposalAcl, ProposalClass, ProposalId, ProposalView,
    RevertCall, Reverted, SettleError, Settled, Validated,
};

use self::entity::{Loaded, Patch, Prefix, Show, flatten, is_pii, load, mask, parse_patch};
use crate::{
    LateCrm, SCHEMA, pii,
    repo::{self, Which},
    service::{
        Failure, Service, in_tx, origin_of, provenance::Source, require_row, timeline::NewItem,
    },
};

/// Field changes to a company, deal or person.
pub const FIELD_KIND: &str = "crm.field";
/// Closing a deal as won or lost.
pub const CLOSE_KIND: &str = "crm.deal_close";
/// A new company (with its deal) or a new contact.
pub const CREATE_KIND: &str = "crm.create";
/// Merging a duplicate company or person into another (CC6 D11): always reviewed, applied by an
/// administrator.
pub const MERGE_KIND: &str = "crm.merge";

/// The four CRM proposal kinds over one late dependency cell.
#[must_use]
pub fn apply_handlers(late: &LateCrm) -> Vec<Arc<dyn ApplyHandler>> {
    [Kind::Field, Kind::Close, Kind::Create, Kind::Merge]
        .into_iter()
        .map(|kind| {
            Arc::new(Handler {
                late: late.clone(),
                kind,
            }) as Arc<dyn ApplyHandler>
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Field,
    Close,
    Create,
    Merge,
}

struct Handler {
    late: LateCrm,
    kind: Kind,
}

// ------------------------------------------------------------------------------- errors

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn invalid(message: &str) -> ApplyError {
    refused(ErrorCode::ValidationFailed, message)
}

fn unknown() -> ApplyError {
    ApplyError::Unknown("the CRM operation could not be confirmed".into())
}

fn from_crm(error: CrmError) -> ApplyError {
    match error {
        // A dependency failed before anything was written; the reconciler may try again.
        CrmError::Unavailable => unknown(),
        CrmError::VersionConflict { current } => ApplyError::Stale {
            current: json!({"version": current}),
        },
        other => refused(other.error_code(), &other.to_string()),
    }
}

/// Only errors raised inside the transaction, before COMMIT, are certain; a database failure may
/// be a failed COMMIT and is `Unknown`.
fn from_failure(failure: Failure, reverting: bool) -> ApplyError {
    match failure {
        Failure::Stale { current, .. } => {
            let current = json!({"version": current});
            if reverting {
                ApplyError::Conflict { current }
            } else {
                ApplyError::Stale { current }
            }
        }
        Failure::Error(error) => from_crm(error),
        Failure::Transient(_) | Failure::Directory(_) => from_crm(CrmError::Unavailable),
        Failure::Db(_) | Failure::Restart | Failure::Replayed => unknown(),
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ApplyError> {
    serde_json::from_value(value).map_err(|_| invalid("the CRM proposal payload is invalid"))
}

fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}

// ------------------------------------------------------------------------ proposal reading

fn target(view: &ProposalView) -> Result<(Prefix, uuid::Uuid, String), ApplyError> {
    let t = view
        .target
        .as_ref()
        .ok_or_else(|| invalid("a CRM proposal of this kind needs a target"))?;
    let reference = t.reference.to_string();
    let prefix = Prefix::of(&reference).ok_or_else(|| invalid("the target is not a CRM entity"))?;
    Ok((prefix, t.id, reference))
}

fn base_version(view: &ProposalView) -> Result<Version, ApplyError> {
    view.base_version
        .or_else(|| {
            view.payload
                .get("base_version")
                .and_then(Value::as_i64)
                .and_then(|v| Version::try_from(v).ok())
        })
        .ok_or_else(|| refused(ErrorCode::PreconditionRequired, "base_version is required"))
}

fn loop_run(actor: &Actor) -> bool {
    matches!(actor, Actor::Agent { agent, .. } if agent.kind == AgentKind::LoopRun)
}

fn agent(actor: &Actor) -> bool {
    matches!(actor, Actor::Agent { .. })
}

/// A loop run's proposal is never applied directly.
fn loop_floor(view: &ProposalView) -> Option<PolicyFloor> {
    loop_run(&view.proposer).then_some(PolicyFloor::Review)
}

/// The proposed fields, flat (`custom.<key>`), with the reviewer's edits on top.
fn effective(view: &ProposalView, edits: Option<&Value>) -> Result<Map<String, Value>, ApplyError> {
    let changes = view
        .payload
        .get("changes")
        .and_then(Value::as_object)
        .ok_or_else(|| invalid("a changes object is required"))?;
    let mut flat = flatten(changes).map_err(|m| invalid(&m))?;
    if flat.is_empty() {
        return Err(invalid("at least one field must change"));
    }
    if let Some(edits) = edits.or(view.edits.as_ref()) {
        let edits = edits
            .as_object()
            .ok_or_else(|| invalid("reviewer edits must be a field patch"))?;
        let edits = flatten(edits).map_err(|m| invalid(&m))?;
        if edits.keys().any(|k| !flat.contains_key(k)) {
            return Err(refused(
                ErrorCode::Forbidden,
                "reviewer edits must name proposed fields",
            ));
        }
        flat.extend(edits);
    }
    Ok(flat)
}

/// The source recorded for fields an approved proposal writes: its proposer, evidence,
/// confidence and the proposal itself.
fn source_of(view: &ProposalView) -> Source {
    let mut source = Source::of_actor(&view.proposer);
    source.proposal_ref = Some(view.key.to_string());
    source.with_evidence(
        view.payload.get("evidence").cloned(),
        view.payload.get("confidence").and_then(Value::as_f64),
    )
}

/// The deal fields that always need a person's review when an agent sets them.
const PRICING_FIELDS: &[&str] = &["price_id", "quantity", "value_cents"];

fn value_type(field: &str) -> DiffValueType {
    match field {
        "owner_id" => DiffValueType::People,
        "value_cents" => DiffValueType::Money,
        "stage" | "status" | "relationship" => DiffValueType::Enum,
        "emails" => DiffValueType::List,
        _ => DiffValueType::Text,
    }
}

fn label(field: &str) -> String {
    field.replace(['_', '.'], " ")
}

// ------------------------------------------------------------------------- the handler

type Work<T> = Arc<
    dyn for<'t> Fn(&'t Service, &'t mut Tx, &'t Ctx) -> BoxFuture<'t, Result<T, Failure>>
        + Send
        + Sync,
>;

fn work<T, F>(f: F) -> Work<T>
where
    F: for<'t> Fn(&'t Service, &'t mut Tx, &'t Ctx) -> BoxFuture<'t, Result<T, Failure>>
        + Send
        + Sync
        + 'static,
{
    Arc::new(f)
}

/// One ledgered operation of a proposal.
struct Op {
    proposal: ProposalId,
    op: &'static str,
    attempt: Attempt,
    reverting: bool,
}

impl Op {
    fn apply(view: &ProposalView, attempt: Attempt) -> Self {
        Self {
            proposal: view.id,
            op: "apply",
            attempt,
            reverting: false,
        }
    }
    fn revert(view: &ProposalView, attempt: Attempt) -> Self {
        Self {
            proposal: view.id,
            op: "revert",
            attempt,
            reverting: true,
        }
    }
}

enum Run<T> {
    Replayed(Value),
    Fenced,
    Fresh(T),
}

impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .deps()
            .cloned()
            .map(Service::new)
            .ok_or_else(unknown)
    }

    /// Runs `change` under the ledger row of `(proposal, op)`: a recorded result is returned
    /// before anything else, a fenced generation is refused, and the result is recorded in the
    /// transaction that writes the change.
    async fn ledgered<T>(
        &self,
        s: &Service,
        cx: &Ctx,
        run: Op,
        change: Work<T>,
    ) -> Result<T, ApplyError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned + Send + 'static,
    {
        let Op {
            proposal,
            op,
            attempt: generation,
            reverting,
        } = run;
        let id = proposal.as_uuid();
        let through = attempt(generation);
        let ran = in_tx(&s.deps.db, cx, {
            let (s, caller, change) = (s.clone(), cx.clone(), change.clone());
            move |tx| {
                let (s, cx, change) = (s.clone(), caller.clone(), change.clone());
                Box::pin(async move {
                    let (fence, result) = ledger::lock(tx, id, op).await?;
                    if let Some(result) = result {
                        return Ok(Run::Replayed(result));
                    }
                    if through <= fence {
                        return Ok(Run::Fenced);
                    }
                    let done = change(&s, tx, &cx).await?;
                    let value = serde_json::to_value(&done).map_err(|_| Failure::Restart)?;
                    ledger::record(tx, id, op, &value).await?;
                    Ok(Run::Fresh(done))
                })
            }
        })
        .await
        .map_err(|f| from_failure(f, reverting))?;
        match ran {
            Run::Fresh(done) => Ok(done),
            Run::Replayed(value) => serde_json::from_value(value).map_err(|_| unknown()),
            Run::Fenced => Err(ApplyError::Fenced),
        }
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        match self.kind {
            Kind::Field => FIELD_KIND,
            Kind::Close => CLOSE_KIND,
            Kind::Create => CREATE_KIND,
            Kind::Merge => MERGE_KIND,
        }
    }

    fn class(&self) -> ProposalClass {
        if self.kind == Kind::Create {
            ProposalClass::EntityCreate
        } else {
            ProposalClass::EntityPatch
        }
    }

    /// A company's project is the one its payload names (or the caller's own), resolved and
    /// authorized as a direct create; a contact lands in its company's project (ADR-0112,
    /// Projects FU2).
    async fn destination_project(
        &self,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Option<uuid::Uuid>, ApplyError> {
        if self.kind != Kind::Create {
            return Ok(None);
        }
        let s = self.service()?;
        match creation(view)? {
            Creation::Company(input) => Ok(Some(proposed_project(&s, cx, &input).await?)),
            Creation::Contact { company, input } => {
                let (which, _, _, _) = s
                    .prep_add_contact(cx, &company, &input)
                    .map_err(|f| from_failure(f, false))?;
                let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
                let row = repo::read_company(&mut tx, cx.principal(), which, false, false)
                    .await
                    .map_err(|f| from_failure(f, false))?;
                let _ = tx.rollback().await;
                Ok(Some(repo::project_of(row.project_id)))
            }
        }
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(from_crm)?;
        match self.kind {
            Kind::Field => self.validate_field(&s, cx, view, edits).await,
            Kind::Close => self.validate_close(&s, cx, view).await,
            Kind::Create => self.validate_create(&s, cx, view).await,
            Kind::Merge => self.validate_merge(&s, cx, view).await,
        }
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(from_crm)?;
        let s = s.sourced(source_of(call.view));
        match self.kind {
            Kind::Field => self.apply_field(&s, cx, call).await,
            Kind::Close => self.apply_close(&s, cx, call).await,
            Kind::Create => self.apply_create(&s, cx, call).await,
            Kind::Merge => self.apply_merge(&s, cx, call).await,
        }
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(from_crm)?;
        match self.kind {
            Kind::Field => self.revert_field(&s, cx, call).await,
            Kind::Close => self.revert_close(&s, cx, call).await,
            Kind::Create => self.revert_create(&s, cx, call).await,
            // A merge moved many rows and minimised the loser; an administrator rebuilds from
            // the merge record instead (ADR-0082).
            Kind::Merge => Err(ApplyError::Unsupported),
        }
    }

    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = || SettleError("CRM settlement unavailable".into());
        let s = self.service().map_err(|_| err())?;
        let cx = Ctx::system("crm.apply", s.deps.clock.clone());
        let mut tx = Tx::begin(&s.deps.db, SCHEMA, &cx)
            .await
            .map_err(|_| err())?;
        // A plugin purge in progress settles nothing (the ledger is purged with the rows).
        if crate::fence::is_set(&mut tx).await.map_err(|_| err())? {
            return Err(err());
        }
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = ledger::lock(&mut tx, id.as_uuid(), name)
            .await
            .map_err(|_| err())?;
        if let Some(value) = value {
            return match op {
                Operation::Apply => serde_json::from_value(value).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(value).map(Settled::Reverted),
            }
            .map_err(|_| err());
        }
        ledger::fence(&mut tx, id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err())?;
        tx.commit().await.map_err(|_| err())?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(from_crm)?;
        match self.kind {
            Kind::Field => self.diff_field(&s, cx, view).await,
            Kind::Close => self.diff_close(&s, cx, view).await,
            Kind::Create => self.diff_create(&s, cx, view).await,
            Kind::Merge => self.diff_merge(&s, cx, view).await,
        }
    }
}

// ------------------------------------------------------------------------------ crm.field

/// A patch checked before the transaction: the typed patch and the service's own pre-checks.
async fn prepare(s: &Service, cx: &Ctx, patch: &Patch) -> Result<Prepared, ApplyError> {
    Ok(match patch {
        Patch::Company(p) => Prepared::Company(
            s.prep_company_patch(p)
                .await
                .map_err(|f| from_failure(f, false))?,
        ),
        Patch::Deal(p) => Prepared::Deal(
            s.prep_deal_patch(p)
                .await
                .map_err(|f| from_failure(f, false))?,
        ),
        Patch::Person(p) => Prepared::Person(Box::new(
            s.prep_person_patch(cx, p)
                .map_err(|f| from_failure(f, false))?,
        )),
    })
}

enum Prepared {
    Company(crate::service::CompanyPrep),
    Deal(Option<Option<String>>),
    Person(Box<crate::service::PersonPrep>),
}

/// Writes `patch` through the service in the caller's transaction; returns the new version.
#[allow(clippy::too_many_arguments)]
async fn write_patch(
    s: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    id: Uuid,
    patch: &Patch,
    prep: &Prepared,
    expected: Version,
    restore: Option<crate::service::ValueRestore>,
) -> Result<Version, Failure> {
    let which = Which::Id(id);
    Ok(match (patch, prep) {
        (Patch::Company(p), Prepared::Company((name, website, source))) => {
            s.update_company_tx(
                tx,
                cx,
                which,
                p.clone(),
                name.clone(),
                website.clone(),
                source.clone(),
                Some(expected),
            )
            .await?
            .version
        }
        (Patch::Deal(p), Prepared::Deal(source)) => {
            s.update_deal_restoring(
                tx,
                cx,
                which,
                p.clone(),
                source.clone(),
                Some(expected),
                restore,
            )
            .await?
            .version
        }
        (Patch::Person(p), Prepared::Person(prep)) => {
            let (name, emails, phone, linkedin, _) = (**prep).clone();
            s.update_person_tx(
                tx,
                cx,
                which,
                p,
                name,
                emails,
                phone,
                linkedin,
                Some(expected),
            )
            .await?
            .version
        }
        _ => return Err(CrmError::Unavailable.into()),
    })
}

impl Handler {
    async fn validate_field(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let (prefix, id, _) = target(view)?;
        let flat = effective(view, edits)?;
        let patch = parse_patch(prefix, &flat).map_err(|m| invalid(&m))?;
        let fields: Vec<String> = flat.keys().cloned().collect();
        let personal = fields.iter().any(|f| is_pii(f));
        if personal && !pii::can_see(cx.principal()) {
            return Err(refused(
                ErrorCode::Forbidden,
                "personal fields need the crm.pii data class",
            ));
        }
        prepare(s, cx, &patch).await?;
        let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
        let loaded = load(&mut tx, cx, prefix, id, false)
            .await
            .map_err(|f| from_failure(f, false))?;
        require_row(cx, Action::Write, &loaded.guard()).map_err(from_crm)?;
        // A loop run is always held; an agent is held when it would overwrite a human value, and
        // whenever it sets a deal's Stripe price, quantity or value (ADR-0111, CRM-FR-46: pricing is a
        // commercial decision, so the floor does not depend on any grant or earlier source).
        let floor = if loop_run(&view.proposer)
            || (agent(&view.proposer)
                && (fields.iter().any(|f| PRICING_FIELDS.contains(&f.as_str()))
                    || human_sourced(&mut tx, loaded.id(), &fields).await?))
        {
            Some(PolicyFloor::Review)
        } else {
            None
        };
        let _ = tx.rollback().await;
        let current = loaded.values(&fields, Show::of(cx).omit_if_masked());
        if loaded.version() != base_version(view)? {
            return Err(ApplyError::Stale {
                current: json!({"version": loaded.version(), "fields": current}),
            });
        }
        Ok(Validated {
            version: Some(loaded.version()),
            fields,
            field_classes: if personal {
                vec![DataClass::CrmPii]
            } else {
                Vec::new()
            },
            current,
            policy_floor: floor,
            acl: None,
        })
    }

    async fn apply_field(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (prefix, id, reference) = target(&view)?;
        let base = base_version(&view)?;
        let flat = effective(&view, call.edits)?;
        let patch = Arc::new(parse_patch(prefix, &flat).map_err(|m| invalid(&m))?);
        let prep = Arc::new(prepare(s, cx, &patch).await?);
        let fields: Vec<String> = flat.keys().cloned().collect();
        let change = work({
            let (view, patch, prep, fields, reference) =
                (view.clone(), patch, prep, fields, reference);
            move |s, tx, cx| {
                let (view, patch, prep, fields, reference) = (
                    view.clone(),
                    patch.clone(),
                    prep.clone(),
                    fields.clone(),
                    reference.clone(),
                );
                Box::pin(async move {
                    let loaded = load(tx, cx, prefix, id, true).await?;
                    require_row(cx, Action::Write, &loaded.guard())?;
                    let before = loaded.values(&fields, Show::Clear);
                    // An automatic value is restored as automatic (null returns it to the
                    // price's value), not as its old number held by hand; the number stays
                    // in `fields` for the diff.
                    // Only a priced deal has a rule value to return to (CP3c: a deal with no
                    // price keeps its stored number, restored as a typed amount).
                    let priced = match &loaded {
                        Loaded::Deal(d) => crate::service::pricing::load_price(tx, d.id)
                            .await?
                            .is_some(),
                        _ => false,
                    };
                    let automatic: Vec<&str> = match &loaded {
                        Loaded::Deal(d)
                            if priced
                                && !d.value_is_manual
                                && before.contains_key("value_cents") =>
                        {
                            vec!["value_cents"]
                        }
                        _ => vec![],
                    };
                    // A pricing proposal can change the amounts and the flag as a side effect, so
                    // the inverse records them whole (null included) for an exact restore.
                    let deal_values = match &loaded {
                        Loaded::Deal(d)
                            if fields.iter().any(|f| PRICING_FIELDS.contains(&f.as_str())) =>
                        {
                            Some(json!({
                                "monthly": d.value_cents,
                                "one_time": d.value_one_time_cents,
                                "manual": d.value_is_manual,
                            }))
                        }
                        _ => None,
                    };
                    let version = write_patch(s, tx, cx, id, &patch, &prep, base, None).await?;
                    if loop_run(&view.proposer)
                        && let Some(company_id) = loaded.company_id()
                    {
                        let deal_id = (prefix == Prefix::Deal).then_some(id);
                        s.insert_item(
                            tx,
                            &NewItem {
                                company_id,
                                deal_id,
                                person_id: None,
                                occurred_at: cx.now(),
                                kind: "enrichment.applied".into(),
                                source_module: "crm",
                                subject_ref: Some(reference.clone()),
                                visibility_ref: reference.clone(),
                                visibility_entity_id: id,
                                dedupe_key: format!("enrichment:{}", view.id.as_uuid()),
                                payload: json!({
                                    "proposal": view.key.to_string(),
                                    "entity": reference,
                                    "fields": fields.iter().filter(|f| !is_pii(f)).collect::<Vec<_>>(),
                                    "confidence": view.payload.get("confidence"),
                                }),
                            },
                        )
                        .await?;
                    }
                    Ok(Applied {
                        version: Some(version),
                        created_ref: None,
                        created_id: None,
                        at: cx.now(),
                        inverse: json!({"fields": before, "target": reference, "automatic": automatic, "deal_values": deal_values}),
                    })
                })
            }
        });
        self.ledgered(s, cx, Op::apply(&view, call.attempt), change)
            .await
    }

    async fn revert_field(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &RevertCall<'_>,
    ) -> Result<Reverted, ApplyError> {
        let view = call.view.clone();
        let (prefix, id, _) = target(&view)?;
        let applied_version = call
            .applied
            .version
            .ok_or_else(|| invalid("the recorded change has no version"))?;
        let mut inverse = call.applied.inverse["fields"]
            .as_object()
            .cloned()
            .ok_or_else(|| invalid("invalid inverse"))?;
        let recorded = &call.applied.inverse["deal_values"];
        let typed = (prefix == Prefix::Deal && recorded.is_object()).then(|| {
            // The typed inverse restores the recorded amounts exactly; the patch carries the
            // price and quantity only.
            inverse.remove("value_cents");
            crate::service::ValueRestore {
                monthly: recorded["monthly"].as_i64(),
                one_time: recorded["one_time"].as_i64(),
                manual: recorded["manual"].as_bool().unwrap_or(false),
            }
        });
        // An inverse recorded before the typed format: `automatic` names a value that returns to
        // the price's value (null). With no price left there is no rule to return to, so the
        // recorded number is restored as it was (or no value, for null).
        let legacy_value = (prefix == Prefix::Deal && typed.is_none())
            .then(|| inverse.get("value_cents").cloned())
            .flatten();
        let legacy_automatic = call.applied.inverse["automatic"]
            .as_array()
            .is_some_and(|a| a.iter().any(|f| f.as_str() == Some("value_cents")));
        if typed.is_none()
            && legacy_automatic
            && let Some(v) = inverse.get_mut("value_cents")
        {
            *v = Value::Null;
        }
        let patch = Arc::new(parse_patch(prefix, &inverse).map_err(|m| invalid(&m))?);
        let prep = Arc::new(prepare(s, cx, &patch).await?);
        let change = work(move |s, tx, cx| {
            let (patch, prep) = (patch.clone(), prep.clone());
            let legacy_value = legacy_value.clone();
            Box::pin(async move {
                let loaded = load(tx, cx, prefix, id, true).await?;
                require_row(cx, Action::Write, &loaded.guard())?;
                if loaded.version() != applied_version {
                    return Err(Failure::Stale {
                        expected: applied_version,
                        current: loaded.version(),
                        id,
                        body: Value::Null,
                    });
                }
                let mut restore = typed;
                if let (Some(value), Loaded::Deal(d), Patch::Deal(p)) =
                    (&legacy_value, &loaded, &*patch)
                {
                    let priced_after = match &p.price_id {
                        Some(set) => set.is_some(),
                        None => crate::service::pricing::load_price(tx, d.id)
                            .await?
                            .is_some(),
                    };
                    if !priced_after && (legacy_automatic || value.is_null()) {
                        restore = Some(crate::service::ValueRestore {
                            monthly: value.as_i64(),
                            one_time: None,
                            manual: false,
                        });
                    }
                }
                let version =
                    write_patch(s, tx, cx, id, &patch, &prep, applied_version, restore).await?;
                Ok(Reverted {
                    version: Some(version),
                    at: cx.now(),
                })
            })
        });
        self.ledgered(s, cx, Op::revert(&view, call.attempt), change)
            .await
    }

    async fn diff_field(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (prefix, id, _) = target(view)?;
        let effective_changes = effective(view, view.edits.as_ref())?;
        let mut original = view.clone();
        original.edits = None;
        let proposed = effective(&original, None)?;
        let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
        let loaded = load(&mut tx, cx, prefix, id, false)
            .await
            .map_err(|f| from_failure(f, false))?;
        let _ = tx.rollback().await;
        let show = Show::of(cx);
        let live = |field: &str| loaded.value(field, Show::Clear).unwrap_or(Value::Null);
        let evidence = view.payload.get("evidence").and_then(|e| e.get(0));
        let rows = effective_changes
            .iter()
            .map(|(field, after)| {
                let before = view
                    .applied
                    .as_ref()
                    .and_then(|a| a.inverse["fields"].get(field))
                    .or_else(|| view.validated.as_ref().and_then(|v| v.get(field)))
                    .cloned()
                    .unwrap_or_else(|| live(field));
                let edited = view.edits.as_ref().is_some_and(|e| {
                    flatten(e.as_object().unwrap_or(&Map::new()))
                        .is_ok_and(|f| f.contains_key(field))
                });
                let shown = |value: &Value| {
                    if is_pii(field) && show != Show::Clear {
                        mask(field, value)
                    } else {
                        value.clone()
                    }
                };
                DiffRow {
                    field: field.clone(),
                    label: label(field),
                    value_type: value_type(field),
                    before: shown(&before),
                    after: shown(after),
                    source: evidence.map(|e| DiffSource {
                        label: e["label"].as_str().unwrap_or("Source").to_owned(),
                        url: e["url"].as_str().map(str::to_owned),
                        reference: None,
                        quote: e["quote"].as_str().map(str::to_owned),
                    }),
                    confidence: view.payload.get("confidence").and_then(Value::as_f64),
                    edited: Some(edited),
                    proposed: edited.then(|| shown(proposed.get(field).unwrap_or(&Value::Null))),
                }
            })
            .collect();
        Ok(DiffDoc::EntityPatch { rows })
    }
}

impl Show {
    /// The values `Validated.current` may carry: personal values only for a holder.
    fn omit_if_masked(self) -> Self {
        if self == Self::Mask { Self::Omit } else { self }
    }
}

/// Whether any of `fields` currently has a value a person or an import set (CRM-FR-33).
async fn human_sourced(tx: &mut Tx, entity: Uuid, fields: &[String]) -> Result<bool, ApplyError> {
    // A deal's stage is workflow, not a value an enrichment protects: a thread moves cards.
    let fields: Vec<&String> = fields.iter().filter(|f| *f != "stage").collect();
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM crm.field_source WHERE entity_id = $1 AND field_key = ANY($2) \
         AND source_kind IN ('user', 'import'))",
    )
    .bind(entity)
    .bind(fields)
    .fetch_one(&mut **tx)
    .await
    .map_err(|_| unknown())
}

/// The live deals of a company with their versions: what a `crm.create` company revert compares.
async fn deal_versions(tx: &mut Tx, company: Uuid) -> Result<Value, Failure> {
    let rows: Vec<(Uuid, Version)> = sqlx::query_as(
        "SELECT id, version FROM crm.deal WHERE company_id = $1 AND deleted_at IS NULL AND status <> 'merged' \
         ORDER BY id",
    )
    .bind(company)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Value::Array(
        rows.into_iter()
            .map(|(id, version)| json!({"id": id, "version": version}))
            .collect(),
    ))
}

/// The editable state of an affiliation, or null when it is gone.
async fn link_state(tx: &mut Tx, company: Uuid, person: Uuid) -> Result<Value, Failure> {
    let row: Option<(Option<String>, bool, bool)> = sqlx::query_as(
        "SELECT title, is_primary_contact, is_current FROM crm.affiliation \
         WHERE company_id = $1 AND person_id = $2",
    )
    .bind(company)
    .bind(person)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.map_or(
        Value::Null,
        |(title, primary, current)| json!({"title": title, "primary": primary, "current": current}),
    ))
}

// -------------------------------------------------------------------------- crm.deal_close

fn close_input(view: &ProposalView) -> Result<CloseDeal, ApplyError> {
    let mut payload = view.payload.clone();
    if let Some(object) = payload.as_object_mut() {
        object.remove("base_version");
        object.remove("evidence");
    }
    parse(payload)
}

impl Handler {
    async fn validate_close(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Validated, ApplyError> {
        let (prefix, id, _) = target(view)?;
        if prefix != Prefix::Deal {
            return Err(invalid("only a deal can be closed"));
        }
        let input = close_input(view)?;
        Service::close_reason(&input).map_err(|f| from_failure(f, false))?;
        let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
        let loaded = load(&mut tx, cx, prefix, id, false)
            .await
            .map_err(|f| from_failure(f, false))?;
        let _ = tx.rollback().await;
        require_row(cx, Action::Write, &loaded.guard()).map_err(from_crm)?;
        let Loaded::Deal(deal) = &loaded else {
            return Err(invalid("only a deal can be closed"));
        };
        let current: Map<String, Value> = [
            ("status".to_owned(), json!(deal.status)),
            ("lost_reason".to_owned(), json!(deal.lost_reason)),
        ]
        .into_iter()
        .collect();
        if deal.version != base_version(view)? {
            return Err(ApplyError::Stale {
                current: json!({"version": deal.version, "fields": current}),
            });
        }
        Ok(Validated {
            version: Some(deal.version),
            fields: vec!["status".into(), "lost_reason".into()],
            field_classes: Vec::new(),
            current,
            // Won and Lost are reviewed whoever proposes (PRD-10 section 9).
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply_close(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (prefix, id, _) = target(&view)?;
        let base = base_version(&view)?;
        let input = Arc::new(close_input(&view)?);
        let reason = Service::close_reason(&input).map_err(|f| from_failure(f, false))?;
        let change = work(move |s, tx, cx| {
            let (input, reason) = (input.clone(), reason.clone());
            Box::pin(async move {
                let loaded = load(tx, cx, prefix, id, true).await?;
                require_row(cx, Action::Write, &loaded.guard())?;
                let Loaded::Deal(old) = &loaded else {
                    return Err(CrmError::NotFound.into());
                };
                let inverse = json!({
                    "status": old.status,
                    "stage": old.stage_key,
                    "lost_reason": old.lost_reason,
                });
                let closed = s
                    .close_deal_tx(tx, cx, Which::Id(id), &input, reason, Some(base))
                    .await?;
                Ok(Applied {
                    version: Some(closed.version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse,
                })
            })
        });
        self.ledgered(s, cx, Op::apply(&view, call.attempt), change)
            .await
    }

    async fn revert_close(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &RevertCall<'_>,
    ) -> Result<Reverted, ApplyError> {
        let view = call.view.clone();
        let (prefix, id, _) = target(&view)?;
        let applied_version = call
            .applied
            .version
            .ok_or_else(|| invalid("the recorded change has no version"))?;
        let inverse = call.applied.inverse.clone();
        let previous = inverse["status"].as_str().unwrap_or("open").to_owned();
        let stage = inverse["stage"].as_str().unwrap_or_default().to_owned();
        let reason = inverse["lost_reason"].as_str().map(str::to_owned);
        let outcome: Option<CloseOutcome> = match previous.as_str() {
            "won" => Some(CloseOutcome::Won),
            "lost" => Some(CloseOutcome::Lost),
            _ => None,
        };
        let change = work(move |s, tx, cx| {
            let (stage, reason) = (stage.clone(), reason.clone());
            Box::pin(async move {
                let loaded = load(tx, cx, prefix, id, true).await?;
                require_row(cx, Action::Write, &loaded.guard())?;
                if loaded.version() != applied_version {
                    return Err(Failure::Stale {
                        expected: applied_version,
                        current: loaded.version(),
                        id,
                        body: Value::Null,
                    });
                }
                let deal = match outcome {
                    None => {
                        s.reopen_deal_tx(
                            tx,
                            cx,
                            Which::Id(id),
                            &ReopenDeal { stage },
                            Some(applied_version),
                        )
                        .await?
                    }
                    Some(outcome) => {
                        let input = CloseDeal {
                            outcome,
                            reason: reason.clone(),
                            next_actions: wrapt_crm_api::NextActionsOnClose::Keep,
                        };
                        s.close_deal_tx(
                            tx,
                            cx,
                            Which::Id(id),
                            &input,
                            reason,
                            Some(applied_version),
                        )
                        .await?
                    }
                };
                Ok(Reverted {
                    version: Some(deal.version),
                    at: cx.now(),
                })
            })
        });
        self.ledgered(s, cx, Op::revert(&view, call.attempt), change)
            .await
    }

    async fn diff_close(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (prefix, id, _) = target(view)?;
        let input = close_input(view)?;
        let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
        let loaded = load(&mut tx, cx, prefix, id, false)
            .await
            .map_err(|f| from_failure(f, false))?;
        let _ = tx.rollback().await;
        let Loaded::Deal(deal) = loaded else {
            return Err(invalid("only a deal can be closed"));
        };
        let recorded = |key: &str, live: Value| {
            view.applied
                .as_ref()
                .and_then(|a| a.inverse.get(key))
                .cloned()
                .unwrap_or(live)
        };
        let row = |field: &str, ty, before: Value, after: Value| DiffRow {
            field: field.into(),
            label: label(field),
            value_type: ty,
            before,
            after,
            source: None,
            confidence: None,
            edited: Some(false),
            proposed: None,
        };
        let mut rows = vec![row(
            "status",
            DiffValueType::Enum,
            recorded("status", json!(deal.status)),
            json!(input.outcome.as_str()),
        )];
        if input.outcome == CloseOutcome::Lost || input.reason.is_some() {
            rows.push(row(
                "lost_reason",
                DiffValueType::Text,
                recorded("lost_reason", json!(deal.lost_reason)),
                json!(input.reason),
            ));
        }
        Ok(DiffDoc::EntityPatch { rows })
    }
}

// ----------------------------------------------------------------------------- crm.merge

/// What a `crm.merge` proposal carries (D11): the survivor, the field and deal choices and why.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct MergePayload {
    pub(crate) entity: MergeEntity,
    pub(crate) into: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) fields: Option<BTreeMap<String, MergeSide>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) deal_survivors: Option<Vec<DealSurvivor>>,
    #[serde(default)]
    pub(crate) reason: Option<String>,
    /// The shell adds the proposer's evidence next to the payload.
    #[serde(default, skip_serializing)]
    pub(crate) evidence: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MergeEntity {
    Company,
    Person,
}

fn merge_payload(view: &ProposalView) -> Result<MergePayload, ApplyError> {
    let mut payload = view.payload.clone();
    if let Some(object) = payload.as_object_mut() {
        object.remove("base_version");
    }
    parse(payload)
}

/// The loser's key and the payload, checked against the entity the target names.
fn merge_target(view: &ProposalView) -> Result<(String, MergePayload), ApplyError> {
    let (prefix, _, reference) = target(view)?;
    let payload = merge_payload(view)?;
    match (prefix, payload.entity) {
        (Prefix::Company, MergeEntity::Company) | (Prefix::Person, MergeEntity::Person) => {
            Ok((reference, payload))
        }
        _ => Err(invalid("the target does not match the merged entity")),
    }
}

impl Handler {
    async fn validate_merge(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Validated, ApplyError> {
        let (reference, payload) = merge_target(view)?;
        if payload.entity == MergeEntity::Person && !pii::can_see(cx.principal()) {
            return Err(refused(
                ErrorCode::Forbidden,
                "personal fields need the crm.pii data class",
            ));
        }
        let (version, status) = match payload.entity {
            MergeEntity::Company => s.check_company_pair(cx, &reference, &payload.into).await,
            MergeEntity::Person => s.check_person_pair(cx, &reference, &payload.into).await,
        }
        .map_err(|f| from_failure(f, false))?;
        let current: Map<String, Value> =
            [("status".to_owned(), json!(status))].into_iter().collect();
        Ok(Validated {
            version: Some(version),
            fields: vec!["status".into()],
            field_classes: Vec::new(),
            current,
            // A merge is reviewed whoever proposes it (PRD-10 section 9).
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply_merge(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (reference, payload) = merge_target(&view)?;
        let expected = view.base_version;
        let payload = Arc::new(payload);
        let reference = Arc::new(reference);
        let change = work(move |s, tx, cx| {
            let (payload, reference) = (payload.clone(), reference.clone());
            Box::pin(async move {
                // The reviewer must be an administrator (D1); checked after the ledger row is
                // locked, so a replay returns the recorded result first.
                s.merge_admin(cx)?;
                let (survivor, version) = match payload.entity {
                    MergeEntity::Company => {
                        let input = MergeCompany {
                            into: payload.into.clone(),
                            fields: payload.fields.clone(),
                            deal_survivors: payload.deal_survivors.clone(),
                        };
                        let c = s
                            .merge_company_tx(tx, cx, &reference, &input, expected)
                            .await?;
                        (c.key, c.version)
                    }
                    MergeEntity::Person => {
                        let input = MergePerson {
                            into: payload.into.clone(),
                            fields: payload.fields.clone(),
                        };
                        let p = s
                            .merge_person_tx(tx, cx, &reference, &input, expected)
                            .await?;
                        (p.key, p.version)
                    }
                };
                Ok(Applied {
                    version: Some(version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse: json!({"from": *reference, "into": survivor}),
                })
            })
        });
        self.ledgered(s, cx, Op::apply(&view, call.attempt), change)
            .await
    }

    async fn diff_merge(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (reference, payload) = merge_target(view)?;
        let status = match view.applied {
            Some(_) => "active".to_owned(),
            None => {
                let (_, status) = match payload.entity {
                    MergeEntity::Company => {
                        s.check_company_pair(cx, &reference, &payload.into).await
                    }
                    MergeEntity::Person => s.check_person_pair(cx, &reference, &payload.into).await,
                }
                .map_err(|f| from_failure(f, false))?;
                status
            }
        };
        let row = |field: &str, ty, before: Value, after: Value| DiffRow {
            field: field.into(),
            label: label(field),
            value_type: ty,
            before,
            after,
            source: None,
            confidence: None,
            edited: Some(false),
            proposed: None,
        };
        let mut rows = vec![
            row(
                "status",
                DiffValueType::Enum,
                json!(status),
                json!("merged"),
            ),
            row(
                "merged into",
                DiffValueType::Text,
                Value::Null,
                json!(payload.into),
            ),
        ];
        for (field, side) in payload.fields.iter().flatten() {
            let (before, after) = match side {
                MergeSide::Loser => (json!(payload.into), json!(reference)),
                MergeSide::Survivor => (json!(reference), json!(payload.into)),
            };
            rows.push(row(field, value_type(field), before, after));
        }
        // Which deal of each conflicting pipeline survives: the effective choice, so two
        // proposals that merge away different deals never read alike. `after` is the kept deal
        // and `before` the one merged away, each with its stage (never raw ids).
        if payload.entity == MergeEntity::Company {
            let choices = s
                .merge_deal_choices(
                    cx,
                    &reference,
                    &payload.into,
                    payload.deal_survivors.as_deref(),
                    view.applied.is_some(),
                )
                .await
                .map_err(|f| from_failure(f, false))?;
            for c in choices {
                let side =
                    |d: &wrapt_crm_api::DealSummary| json!({"ref": d.key, "stage": d.stage_name});
                rows.push(row(
                    &format!("deal in {}", c.pipeline),
                    DiffValueType::Text,
                    side(&c.merged),
                    side(&c.kept),
                ));
            }
        }
        Ok(DiffDoc::EntityPatch { rows })
    }
}

// ---------------------------------------------------------------------------- crm.create

enum Creation {
    Company(Box<CreateCompany>),
    Contact { company: String, input: AddContact },
}

fn creation(view: &ProposalView) -> Result<Creation, ApplyError> {
    match view.payload.get("entity").and_then(Value::as_str) {
        Some("company") => {
            let mut input: CreateCompany = parse(
                view.payload
                    .get("company")
                    .cloned()
                    .ok_or_else(|| invalid("a company is required"))?,
            )?;
            if let Some(deal) = view.payload.get("deal").filter(|d| !d.is_null()) {
                input.deal = Some(parse::<NewCompanyDeal>(deal.clone())?);
            }
            if input.origin.is_none() && loop_run(&view.proposer) {
                input.origin = Some(Origin::Loop);
            }
            Ok(Creation::Company(Box::new(input)))
        }
        Some("contact") => {
            let company = view
                .payload
                .get("company")
                .and_then(Value::as_str)
                .ok_or_else(|| invalid("a company key is required"))?
                .to_owned();
            let person: PersonRef = parse(
                view.payload
                    .get("person")
                    .cloned()
                    .ok_or_else(|| invalid("a person is required"))?,
            )?;
            let input = AddContact {
                person,
                title: view
                    .payload
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                is_primary_contact: view
                    .payload
                    .get("primary")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            };
            Ok(Creation::Contact { company, input })
        }
        _ => Err(invalid("entity must be company or contact")),
    }
}

/// The project a company proposal creates in. The payload's `project` is not trusted (the generic
/// `review.propose` tool accepts any payload): it is resolved and authorized for writing in the
/// context of the principal that validates or applies, with the same rules as a direct create
/// (access, module switch), and a project archived meanwhile is refused.
async fn proposed_project(
    s: &Service,
    cx: &Ctx,
    input: &CreateCompany,
) -> Result<uuid::Uuid, ApplyError> {
    let s = s.for_create(input.project.as_deref());
    let project = s.project(cx, true).await.map_err(from_crm)?;
    s.writable(cx, Some(project)).await.map_err(from_crm)?;
    Ok(project)
}

fn org_acl() -> ProposalAcl {
    ProposalAcl {
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: None,
    }
}

impl Handler {
    async fn validate_create(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<Validated, ApplyError> {
        let (fields, personal) = match creation(view)? {
            Creation::Company(input) => {
                let (_, _, domains, _) = s
                    .prep_company_create(cx, &input)
                    .await
                    .map_err(|f| from_failure(f, false))?;
                let project = proposed_project(s, cx, &input).await?;
                let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
                let names: Vec<&str> = domains.iter().map(|d| d.0.as_str()).collect();
                let held = s
                    .first_held_by_another(&mut tx, cx.principal(), project, names)
                    .await
                    .map_err(|f| from_failure(f, false))?;
                let _ = tx.rollback().await;
                if let Some(existing) = held {
                    return Err(from_crm(CrmError::Conflict { existing }));
                }
                let value = serde_json::to_value(&*input).map_err(|_| unknown())?;
                let fields: Vec<String> = value
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter(|(_, v)| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                    .map(|(k, _)| k.clone())
                    .collect();
                (fields, false)
            }
            Creation::Contact { company, input } => {
                let (which, _, _, existing) = s
                    .prep_add_contact(cx, &company, &input)
                    .map_err(|f| from_failure(f, false))?;
                let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
                let row = repo::read_company(&mut tx, cx.principal(), which, false, false)
                    .await
                    .map_err(|f| from_failure(f, false))?;
                require_row(cx, Action::Write, &row.guard()).map_err(from_crm)?;
                if let Some(person) = existing {
                    repo::read_person(&mut tx, cx.principal(), person, false)
                        .await
                        .map_err(|_| invalid("the person must be an existing person"))?;
                }
                let _ = tx.rollback().await;
                let personal = matches!(&input.person, PersonRef::New(p)
                    if !p.emails.is_empty() || p.phone.is_some() || p.linkedin_url.is_some());
                (vec!["person".into(), "company".into()], personal)
            }
        };
        s.module_access(cx, Action::Write).map_err(from_crm)?;
        Ok(Validated {
            version: None,
            fields,
            field_classes: if personal {
                vec![DataClass::CrmPii]
            } else {
                Vec::new()
            },
            current: Map::new(),
            policy_floor: loop_floor(view),
            acl: Some(org_acl()),
        })
    }

    async fn apply_create(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        match creation(&view)? {
            Creation::Company(input) => {
                let (name, website, domains, source) = s
                    .prep_company_create(cx, &input)
                    .await
                    .map_err(|f| from_failure(f, false))?;
                let project = proposed_project(s, cx, &input).await?;
                let input = Arc::new(*input);
                let domains = Arc::new(domains);
                let change = work(move |s, tx, cx| {
                    let (input, name, website, domains, source) = (
                        input.clone(),
                        name.clone(),
                        website.clone(),
                        domains.clone(),
                        source.clone(),
                    );
                    Box::pin(async move {
                        let origin = origin_of(cx, input.origin);
                        let company = s
                            .create_company_tx(
                                tx,
                                cx,
                                &input,
                                name,
                                website.map(|w| w.website),
                                &domains,
                                source,
                                origin,
                                project,
                            )
                            .await?;
                        let deals = deal_versions(tx, company.id.as_uuid()).await?;
                        Ok(Applied {
                            version: Some(company.version),
                            created_ref: Some(
                                company.key.parse().map_err(|_| CrmError::Unavailable)?,
                            ),
                            created_id: Some(company.id.as_uuid()),
                            at: cx.now(),
                            inverse: json!({
                                "entity": "company",
                                "id": company.id.as_uuid(),
                                "deals": deals,
                            }),
                        })
                    })
                });
                self.ledgered(s, cx, Op::apply(&view, call.attempt), change)
                    .await
            }
            Creation::Contact { company, input } => {
                let (which, title, prepared, existing) = s
                    .prep_add_contact(cx, &company, &input)
                    .map_err(|f| from_failure(f, false))?;
                let input = Arc::new(input);
                let change = work(move |s, tx, cx| {
                    let (input, title, prepared) = (input.clone(), title.clone(), prepared.clone());
                    Box::pin(async move {
                        let added = s
                            .add_contact_tx(tx, cx, which, &input, &title, &prepared, existing)
                            .await?;
                        let version: Version =
                            sqlx::query_scalar("SELECT version FROM crm.company WHERE id = $1")
                                .bind(added.company_id)
                                .fetch_one(&mut **tx)
                                .await?;
                        let link = link_state(tx, added.company_id, added.person_id).await?;
                        let person_version: Version =
                            sqlx::query_scalar("SELECT version FROM crm.person WHERE id = $1")
                                .bind(added.person_id)
                                .fetch_one(&mut **tx)
                                .await?;
                        Ok(Applied {
                            version: Some(version),
                            created_ref: if added.created {
                                Some(
                                    added
                                        .person_key
                                        .parse()
                                        .map_err(|_| CrmError::Unavailable)?,
                                )
                            } else {
                                None
                            },
                            created_id: added.created.then_some(added.person_id),
                            at: cx.now(),
                            inverse: json!({
                                "entity": "contact",
                                "company": added.company_id,
                                "person": added.person_id,
                                "person_created": added.created,
                                "person_version": person_version,
                                "link": link,
                            }),
                        })
                    })
                });
                self.ledgered(s, cx, Op::apply(&view, call.attempt), change)
                    .await
            }
        }
    }

    async fn revert_create(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &RevertCall<'_>,
    ) -> Result<Reverted, ApplyError> {
        let view = call.view.clone();
        let inverse = call.applied.inverse.clone();
        let applied_version = call
            .applied
            .version
            .ok_or_else(|| invalid("the recorded change has no version"))?;
        let id_of = |key: &str| -> Result<Uuid, ApplyError> {
            inverse[key]
                .as_str()
                .and_then(|v| v.parse().ok())
                .ok_or_else(|| invalid("invalid inverse"))
        };
        match inverse["entity"].as_str() {
            Some("company") => {
                let id = id_of("id")?;
                let recorded_deals = inverse["deals"].clone();
                let change = work(move |s, tx, cx| {
                    let recorded_deals = recorded_deals.clone();
                    Box::pin(async move {
                        let loaded = load(tx, cx, Prefix::Company, id, true).await?;
                        if loaded.version() != applied_version {
                            return Err(Failure::Stale {
                                expected: applied_version,
                                current: loaded.version(),
                                id,
                                body: Value::Null,
                            });
                        }
                        let Loaded::Company(row) = loaded else {
                            return Err(CrmError::NotFound.into());
                        };
                        if deal_versions(tx, id).await? != recorded_deals {
                            return Err(Failure::Stale {
                                expected: applied_version,
                                current: applied_version,
                                id,
                                body: Value::Null,
                            });
                        }
                        let gone = s
                            .lifecycle(tx, cx, Which::Id(id), Some(applied_version), true)
                            .await?;
                        let _ = row;
                        Ok(Reverted {
                            version: Some(gone.version),
                            at: cx.now(),
                        })
                    })
                });
                self.ledgered(s, cx, Op::revert(&view, call.attempt), change)
                    .await
            }
            Some("contact") => {
                let (company, person) = (id_of("company")?, id_of("person")?);
                let created = inverse["person_created"].as_bool().unwrap_or(false);
                let (recorded_link, recorded_person) =
                    (inverse["link"].clone(), inverse["person_version"].clone());
                let change = work(move |s, tx, cx| {
                    let (recorded_link, recorded_person) =
                        (recorded_link.clone(), recorded_person.clone());
                    Box::pin(async move {
                        // Work done after the approval is never removed with it.
                        let person_version: Version =
                            sqlx::query_scalar("SELECT version FROM crm.person WHERE id = $1")
                                .bind(person)
                                .fetch_one(&mut **tx)
                                .await?;
                        let changed = link_state(tx, company, person).await? != recorded_link
                            || (created && json!(person_version) != recorded_person);
                        if changed {
                            return Err(Failure::Stale {
                                expected: applied_version,
                                current: person_version,
                                id: person,
                                body: Value::Null,
                            });
                        }
                        s.remove_contact_tx(tx, cx, Which::Id(company), Which::Id(person))
                            .await?;
                        if created {
                            s.delete_created_person_tx(tx, cx, Which::Id(person), Version::INITIAL)
                                .await?;
                        }
                        let version: Version =
                            sqlx::query_scalar("SELECT version FROM crm.company WHERE id = $1")
                                .bind(company)
                                .fetch_one(&mut **tx)
                                .await?;
                        Ok(Reverted {
                            version: Some(version),
                            at: cx.now(),
                        })
                    })
                });
                self.ledgered(s, cx, Op::revert(&view, call.attempt), change)
                    .await
            }
            _ => Err(invalid("invalid inverse")),
        }
    }

    async fn diff_create(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let _ = s;
        let field = |label: &str, value: Value, ty: &str| DiffField {
            label: label.into(),
            value,
            value_type: ty.into(),
        };
        let show = Show::of(cx);
        Ok(match creation(view)? {
            Creation::Company(input) => {
                let mut fields = vec![field("Name", json!(input.name), "text")];
                if let Some(website) = &input.website {
                    fields.push(field("Website", json!(website), "text"));
                }
                if !input.domains.is_empty() {
                    fields.push(field("Domains", json!(input.domains), "list"));
                }
                if let Some(owner) = &input.owner_id {
                    fields.push(field("Owner", json!(owner.as_uuid()), "people"));
                }
                if let Some(deal) = &input.deal {
                    fields.push(field(
                        "Deal stage",
                        json!(deal.stage.as_deref().unwrap_or("inbound")),
                        "enum",
                    ));
                }
                DiffDoc::EntityCreate {
                    entity_kind: "company".into(),
                    fields,
                }
            }
            Creation::Contact { company, input } => {
                let mut fields = vec![field("Company", json!(company), "refs")];
                match &input.person {
                    PersonRef::Existing(key) => fields.push(field("Person", json!(key), "refs")),
                    PersonRef::New(p) => {
                        fields.push(field("Person", json!(p.full_name), "text"));
                        if !p.emails.is_empty() {
                            let emails: Vec<String> = p
                                .emails
                                .iter()
                                .map(|e| {
                                    if show == Show::Clear {
                                        e.email.clone()
                                    } else {
                                        pii::mask_email(&e.email)
                                    }
                                })
                                .collect();
                            fields.push(field("Emails", json!(emails), "list"));
                        }
                    }
                }
                if let Some(title) = &input.title {
                    fields.push(field("Title", json!(title), "text"));
                }
                fields.push(field(
                    "Primary contact",
                    json!(input.is_primary_contact),
                    "text",
                ));
                DiffDoc::EntityCreate {
                    entity_kind: "contact".into(),
                    fields,
                }
            }
        })
    }
}
