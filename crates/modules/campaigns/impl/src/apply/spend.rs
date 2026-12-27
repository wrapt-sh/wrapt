//! The `campaigns.spend` proposal (plan decision D7): an agent's spend entry, recorded as a manual
//! `spend_entry` when a person approves. The proposal's floor is `Review`; the entry is recorded
//! through the same service function as a person's, in the transaction that holds the ledger row,
//! so a replay returns the first result and never records a second entry. The amount must be in
//! the company currency when proposed and again when approved.

use std::sync::Arc;

use serde_json::{Map, Value, json};
use wrapt_authz::Action;
use wrapt_campaigns_api::NewSpend;
use wrapt_core::Ctx;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, DiffDoc, DiffRow, DiffValueType, PolicyFloor, ProposalView,
    Validated,
};

use super::{Handler, classes, from_error, invalid, label, read_target, redact, target, work};
use crate::repo;
use crate::service::spend::{check_new_spend, prep_spend};
use crate::service::{Service, require_open, require_row, role_of};

/// An agent's manual spend entry, held for a person's yes.
pub const SPEND_KIND: &str = "campaigns.spend";

/// The payload of a `campaigns.spend` proposal: the entry as the REST body carries it.
pub(crate) fn spend_payload(entry: &NewSpend) -> Result<Value, serde_json::Error> {
    Ok(json!({ "entry": serde_json::to_value(entry)? }))
}

fn entry_of(view: &ProposalView) -> Result<NewSpend, ApplyError> {
    let entry = view
        .payload
        .get("entry")
        .cloned()
        .ok_or_else(|| invalid("the spend entry is missing"))?;
    serde_json::from_value(entry).map_err(|_| invalid("the spend entry is invalid"))
}

impl Handler {
    pub(super) async fn validate_spend(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        if edits.or(view.edits.as_ref()).is_some() {
            return Err(super::refused(
                wrapt_core::ErrorCode::Forbidden,
                "a spend entry has nothing to edit",
            ));
        }
        let (_, which) = target(view)?;
        let entry = entry_of(view)?;
        let (row, team, _) = read_target(s, cx, which).await?;
        let company = s
            .company_currency(row.guard().project)
            .await
            .map_err(|e| from_error(e, false))?;
        check_new_spend(&entry, &company).map_err(|e| from_error(e, false))?;
        require_row(cx, Action::Write, &row.guard()).map_err(|e| from_error(e, false))?;
        if !role_of(cx, &row, &team).edits() {
            return Err(from_error(
                wrapt_campaigns_api::CampaignsError::Forbidden,
                false,
            ));
        }
        require_open(&row).map_err(|e| from_error(e, false))?;
        Ok(Validated {
            version: Some(row.version),
            fields: vec!["spend".to_owned()],
            field_classes: classes(&row),
            current: Map::new(),
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    pub(super) async fn apply_spend(
        &self,
        s: &Service,
        cx: &Ctx,
        call: &ApplyCall<'_>,
    ) -> Result<Applied, ApplyError> {
        let view = call.view.clone();
        let (key, which) = target(&view)?;
        if call.edits.or(view.edits.as_ref()).is_some() {
            return Err(super::refused(
                wrapt_core::ErrorCode::Forbidden,
                "a spend entry has nothing to edit",
            ));
        }
        let prepared = Arc::new(prep_spend(&entry_of(&view)?).map_err(|e| from_error(e, false))?);
        let change = work(move |s, tx, cx| {
            let (key, prepared) = (key.clone(), prepared.clone());
            Box::pin(async move {
                let row = s.insert_spend_tx(tx, cx, &key, &prepared).await?;
                let campaign = repo::read_campaign(tx, cx.principal(), which, false).await?;
                Ok(Applied {
                    version: Some(campaign.version),
                    created_ref: None,
                    created_id: None,
                    at: cx.now(),
                    inverse: json!({"entry": row.id}),
                })
            })
        });
        let (applied, _) = self
            .ledgered(s, cx, view.id, "apply", call.attempt, change)
            .await?;
        Ok(applied)
    }

    pub(super) async fn diff_spend(
        &self,
        s: &Service,
        cx: &Ctx,
        view: &ProposalView,
    ) -> Result<DiffDoc, ApplyError> {
        let (_, which) = target(view)?;
        let entry = entry_of(view)?;
        read_target(s, cx, which).await?;
        let row = |field: &str, value_type: DiffValueType, after: Value| DiffRow {
            field: field.to_owned(),
            label: label(field),
            value_type,
            before: Value::Null,
            after,
            source: None,
            confidence: view.payload.get("confidence").and_then(Value::as_f64),
            edited: None,
            proposed: None,
        };
        let mut rows = vec![
            row("date", DiffValueType::Date, json!(entry.date)),
            row(
                "amount",
                DiffValueType::Money,
                json!({"amount_minor": entry.amount.amount_minor, "currency": entry.amount.currency}),
            ),
        ];
        if let Some(c) = entry.channel.as_deref().filter(|c| !c.trim().is_empty()) {
            rows.push(row("channel", DiffValueType::Text, json!(redact(c))));
        }
        if let Some(n) = entry.note.as_deref().filter(|n| !n.trim().is_empty()) {
            rows.push(row("note", DiffValueType::Text, json!(redact(n))));
        }
        if let Some(u) = entry.invoice_url.as_deref() {
            rows.push(row("invoice_url", DiffValueType::Text, json!(u)));
        }
        Ok(DiffDoc::EntityPatch { rows })
    }
}
