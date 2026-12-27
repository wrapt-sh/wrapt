//! The `campaigns.access_grant` proposal (plan CM5b, decisions D1 to D6, amendments A3 and A4): an
//! agent's grant of app access to a partner, held for a person's yes. Approval records the access
//! in the partner's access record through CM4's `apply_record_access_in`, in the transaction that
//! holds the ledger row, moves the partner to `access_granted`, re-arms its reminder and clears
//! the pending marker in the same save. Wrapt grants nothing and sends nothing. The proposal's
//! floor is `Review`; it is never reverted here (`Unsupported`): a person corrects the record.

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{Access, AccessInput, CampaignsError};
use wrapt_core::{Ctx, Version};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, DiffDoc, DiffRow, DiffValueType, PolicyFloor, ProposalView,
    Validated,
};

use super::{
    Handler, classes, from_error, from_failure, invalid, label, read_target, redact, refused,
    target, work,
};
use crate::partner_repo::{self as prepo, PartnerRow};
use crate::service::partners::{ApplyOutcome, ApplyRecordAccess, prep_access, stored};
use crate::service::reads::may_identify;
use crate::service::{Failure, Service, require_open, require_row, role_of};

/// An agent's access grant for a partner, held for a person's yes.
pub const ACCESS_GRANT_KIND: &str = "campaigns.access_grant";

/// The payload of a `campaigns.access_grant` proposal.
pub(crate) fn access_payload(
    campaign: &str,
    partner: Uuid,
    expected: Version,
    access: &AccessInput,
) -> Result<Value, serde_json::Error> {
    Ok(json!({
        "campaign": campaign,
        "partner_id": partner,
        "expected_version": expected,
        "access": serde_json::to_value(access)?,
    }))
}

struct Grant {
    partner: Uuid,
    expected: Version,
    access: AccessInput,
}

fn grant_of(view: &ProposalView, key: &str) -> Result<Grant, ApplyError> {
    let p = &view.payload;
    if p.get("campaign").and_then(Value::as_str) != Some(key) {
        return Err(invalid("the grant names another campaign"));
    }
    let bad = || invalid("the access grant is invalid");
    Ok(Grant {
        partner: serde_json::from_value(p.get("partner_id").cloned().ok_or_else(bad)?)
            .map_err(|_| bad())?,
        // The effective base: the version the shell rebased the proposal to on approval
        // (`target_version`, ADR-0090), else the version the agent read when it filed.
        expected: match view.base_version {
            Some(base) => base,
            None => serde_json::from_value(p.get("expected_version").cloned().ok_or_else(bad)?)
                .map_err(|_| bad())?,
        },
        access: serde_json::from_value(p.get("access").cloned().ok_or_else(bad)?)
            .map_err(|_| bad())?,
    })
}

fn no_edits(view: &ProposalView, edits: Option<&Value>) -> Result<(), ApplyError> {
    if edits.or(view.edits.as_ref()).is_some() {
        return Err(refused(
            wrapt_core::ErrorCode::Forbidden,
            "an access grant has nothing to edit",
        ));
    }
    Ok(())
}

/// The partner as a reader of the campaign sees it; absent is a refusal.
async fn read_partner(
    s: &Service,
    cx: &Ctx,
    campaign: uuid::Uuid,
    id: Uuid,
) -> Result<PartnerRow, ApplyError> {
    let mut tx = s.begin(cx).await.map_err(|f| from_failure(f, false))?;
    let found = prepo::partner(&mut tx, campaign, id, false).await;
    let _ = tx.rollback().await;
    found
        .map_err(|f| from_failure(f, false))?
        .ok_or_else(|| from_error(CampaignsError::NotFound, false))
}

/// The partner's access before the change, as the record stores it.
fn previous_access(partner: &PartnerRow) -> Result<Option<Access>, ApplyError> {
    partner
        .access
        .as_ref()
        .map(stored::<Access>)
        .transpose()
        .map_err(|e| from_error(e, false))
}

/// An access as shown to a reviewer or kept in a result: free text masked, `null` when none.
fn access_json(a: Option<&Access>) -> Value {
    a.map_or(Value::Null, |a| {
        json!({
            "kind": a.kind,
            "length_days": a.length_days,
            "workspace": redact(&a.workspace),
            "granted_at": a.granted_at,
            "expires_at": a.expires_at,
            "note": redact(&a.note),
        })
    })
}

impl Handler {
    pub(super) async fn validate_access(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        no_edits(view, edits)?;
        let (key, which) = super::target(view)?;
        let grant = grant_of(view, &key)?;
        prep_access(&grant.access).map_err(|e| from_error(e, false))?;
        let (row, team, _) = read_target(s, cx, which).await?;
        require_row(cx, Action::Write, &row.guard()).map_err(|e| from_error(e, false))?;
        if !role_of(cx, &row, &team).edits() {
            return Err(from_error(CampaignsError::Forbidden, false));
        }
        require_open(&row).map_err(|e| from_error(e, false))?;
        let partner = read_partner(s, cx, row.id, grant.partner).await?;
        if partner.version != grant.expected {
            return Err(ApplyError::Stale {
                current: json!({"version": partner.version}),
            });
        }
        Ok(Validated {
            version: Some(partner.version),
            fields: vec![format!("partners.{}.access", partner.id)],
            field_classes: classes(&row),
            current: Map::from_iter([(
                format!("partners.{}.access", partner.id),
                access_json(previous_access(&partner)?.as_ref()),
            )]),
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    pub(super) async fn apply_access(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        no_edits(&view, call.edits)?;
        let (key, _) = target(&view)?;
        let grant = grant_of(&view, &key)?;
        let (proposal_id, proposal_key) = (view.id.as_uuid(), view.key.to_string());
        let change = work(move |s, tx, cx| {
            let (key, access, proposal_key) =
                (key.clone(), grant.access.clone(), proposal_key.clone());
            let (partner, expected) = (grant.partner, grant.expected);
            Box::pin(async move {
                let outcome = s
                    .apply_record_access_in(
                        tx,
                        cx,
                        ApplyRecordAccess {
                            campaign: key,
                            partner_id: partner,
                            expected_version: expected,
                            access,
                            proposal_id,
                            proposal_key: Some(proposal_key),
                        },
                    )
                    .await?;
                match outcome {
                    ApplyOutcome::Applied(done) => Ok(Applied {
                        version: Some(done.version),
                        created_ref: None,
                        created_id: None,
                        at: cx.now(),
                        inverse: json!({
                            "partner": done.partner_id,
                            "previous_access": access_json(done.previous.as_ref()),
                        }),
                    }),
                    ApplyOutcome::Stale { current } => {
                        Err(Failure::Error(CampaignsError::VersionConflict { current }))
                    }
                }
            })
        });
        let (applied, _) = self
            .ledgered(s, cx, view.id, "apply", call.attempt, change)
            .await?;
        Ok(applied)
    }

    pub(super) async fn diff_access(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (key, which) = target(view)?;
        let grant = grant_of(view, &key)?;
        let access = prep_access(&grant.access).map_err(|e| from_error(e, false))?;
        let (row, _, _) = read_target(s, cx, which).await?;
        let partner = read_partner(s, cx, row.id, grant.partner).await?;
        let line = |field: &str, value_type: DiffValueType, before: Value, after: Value| DiffRow {
            field: field.to_owned(),
            label: label(field),
            value_type,
            before,
            after,
            source: None,
            confidence: view.payload.get("confidence").and_then(Value::as_f64),
            edited: None,
            proposed: None,
        };
        let previous = previous_access(&partner)?;
        let mut rows = vec![line(
            "partner",
            DiffValueType::Text,
            Value::Null,
            json!(redact(&partner.outlet)),
        )];
        // The person's name needs `dc:crm.pii`; the partner's outlet is always shown.
        if let (Some(person), true) = (&partner.person_key, may_identify(cx)) {
            let names = s
                .deps
                .people
                .person_names(cx, std::slice::from_ref(person))
                .await
                .map_err(|_| from_error(CampaignsError::Unavailable, false))?;
            let name = names
                .get(person)
                .cloned()
                .unwrap_or_else(|| "Unknown person".to_owned());
            rows.push(line(
                "person",
                DiffValueType::Text,
                Value::Null,
                json!(name),
            ));
        }
        // Approval replaces the whole record: a field the grant leaves out is cleared, so every
        // field either side has is shown as before -> after, a removal as an empty after.
        let text = |v: &str| (!v.is_empty()).then(|| json!(redact(v)));
        let fields: [(&str, DiffValueType, Option<Value>, Option<Value>); 6] = [
            (
                "kind",
                DiffValueType::Enum,
                previous.as_ref().map(|a| json!(a.kind)),
                Some(json!(access.kind)),
            ),
            (
                "length_days",
                DiffValueType::Number,
                previous
                    .as_ref()
                    .and_then(|a| a.length_days)
                    .map(|d| json!(d)),
                access.length_days.map(|d| json!(d)),
            ),
            (
                "workspace",
                DiffValueType::Text,
                previous.as_ref().and_then(|a| text(&a.workspace)),
                text(&access.workspace),
            ),
            (
                "granted_at",
                DiffValueType::Date,
                previous.as_ref().map(|a| json!(a.granted_at)),
                Some(json!(access.granted_at)),
            ),
            (
                "expires_at",
                DiffValueType::Date,
                previous
                    .as_ref()
                    .and_then(|a| a.expires_at)
                    .map(|d| json!(d)),
                access.expires_at.map(|d| json!(d)),
            ),
            (
                "note",
                DiffValueType::Text,
                previous.as_ref().and_then(|a| text(&a.note)),
                text(&access.note),
            ),
        ];
        for (field, value_type, before, after) in fields {
            if before.is_some() || after.is_some() {
                rows.push(line(
                    field,
                    value_type,
                    before.unwrap_or(Value::Null),
                    after.unwrap_or(Value::Null),
                ));
            }
        }
        Ok(DiffDoc::EntityPatch { rows })
    }
}
