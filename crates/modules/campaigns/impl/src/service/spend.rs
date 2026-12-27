//! Manual spend: entries with history, the total in the company currency, burn against the plan.
//! No amount is ever converted; an entry in another currency stays listed but is left out of the
//! total and counted. A missing total means no spend was entered, never zero. Agents may not
//! touch spend at all (amendment A1); their proposals are recorded through the same boundary.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Burn, CampaignsError, FieldChange, Money, NewSpend, SpendChange, SpendDeletedV1, SpendEntry,
    SpendPatch, SpendRecordedV1, SpendSummary, SpendUpdatedV1,
};
use wrapt_core::{Ctx, Timestamp, Version};

use super::write::{check_version, money};
use super::{
    Failure, Service, in_tx, invalid, is_admin, is_agent, next_version, require_open, require_row,
    unavailable,
};
use crate::events::facets;
use crate::repo::{self, SpendRow};

const MAX_FIELD: usize = 100;
const MAX_NOTE: usize = 2000;
const MAX_URL: usize = 2048;

/// One stored change of an entry: people by id, resolved to names on read.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stored {
    at: Timestamp,
    by: Uuid,
    from: Value,
    to: Value,
}

fn text(v: &str, max: usize, pointer: &str) -> Result<String, CampaignsError> {
    let v = v.trim();
    if v.chars().count() > max {
        return Err(invalid(pointer, "The text is too long."));
    }
    Ok(v.to_owned())
}

fn invoice(v: &str) -> Result<String, CampaignsError> {
    let v = v.trim();
    let ok = (v.starts_with("https://") || v.starts_with("http://"))
        && v.len() <= MAX_URL
        && !v.chars().any(char::is_whitespace);
    if !ok {
        return Err(invalid(
            "/invoice_url",
            "The invoice is an http or https address.",
        ));
    }
    Ok(v.to_owned())
}

/// The checks of a new entry that need no row: the amount, its currency (the company's), the
/// texts and the invoice address.
pub(crate) fn check_new_spend(entry: &NewSpend, company: &str) -> Result<(), CampaignsError> {
    money(&entry.amount, "/amount")?;
    currency_is(company, &entry.amount.currency)?;
    text(
        entry.channel.as_deref().unwrap_or_default(),
        MAX_FIELD,
        "/channel",
    )?;
    text(entry.note.as_deref().unwrap_or_default(), MAX_NOTE, "/note")?;
    entry.invoice_url.as_deref().map(invoice).transpose()?;
    Ok(())
}

/// A new entry after its checks.
#[derive(Debug, Clone)]
pub(crate) struct PreparedSpend {
    date: wrapt_core::Date,
    amount_minor: i64,
    currency: String,
    channel: String,
    note: String,
    invoice_url: Option<String>,
}

/// Refuses an amount whose currency is not the company's.
fn currency_is(company: &str, currency: &str) -> Result<(), CampaignsError> {
    if currency == company {
        return Ok(());
    }
    Err(CampaignsError::CurrencyMismatch {
        pointer: "/amount/currency".to_owned(),
    })
}

/// The total of the entries in the company currency; `None` when there is none.
pub(crate) fn company_spend(totals: Vec<(String, i64)>, company: &str) -> Option<Money> {
    totals
        .into_iter()
        .find(|(currency, _)| currency == company)
        .map(|(currency, amount_minor)| Money {
            amount_minor,
            currency,
        })
}

/// Validates an entry's shape. Its currency is checked against the project's where the entry is
/// stored ([`Service::insert_spend_tx`]), under the project's money lock.
pub(crate) fn prep_spend(entry: &NewSpend) -> Result<PreparedSpend, CampaignsError> {
    let (amount_minor, currency) = money(&entry.amount, "/amount")?;
    Ok(PreparedSpend {
        date: entry.date,
        amount_minor,
        currency,
        channel: text(
            entry.channel.as_deref().unwrap_or_default(),
            MAX_FIELD,
            "/channel",
        )?,
        note: text(entry.note.as_deref().unwrap_or_default(), MAX_NOTE, "/note")?,
        invoice_url: entry.invoice_url.as_deref().map(invoice).transpose()?,
    })
}

/// An entry the import wrote changes only through the import: `409 campaigns.spend_imported`.
pub(crate) fn refuse_imported(e: &SpendRow) -> Result<(), CampaignsError> {
    if e.source == "import" {
        return Err(CampaignsError::SpendImported);
    }
    Ok(())
}

pub(crate) fn refuse_agent(cx: &Ctx) -> Result<(), CampaignsError> {
    if is_agent(cx) {
        return Err(CampaignsError::AgentUnsupported);
    }
    Ok(())
}

impl Service {
    fn spend_view(
        &self,
        e: &SpendRow,
        people: &std::collections::HashMap<Uuid, wrapt_campaigns_api::UserRef>,
    ) -> Result<SpendEntry, CampaignsError> {
        let person = |id: &Uuid| people.get(id).cloned().ok_or_else(|| unavailable("user"));
        let stored: Vec<Stored> = serde_json::from_value(e.history.clone()).map_err(unavailable)?;
        Ok(SpendEntry {
            id: e.id,
            date: e.spent_on,
            amount: Money {
                amount_minor: e.amount_minor,
                currency: e.currency.clone(),
            },
            channel: e.channel.clone(),
            note: e.note.clone(),
            invoice_url: e.invoice_url.clone(),
            source: e.source.clone(),
            created_by: person(&e.created_by)?,
            history: stored
                .iter()
                .map(|h| {
                    Ok(SpendChange {
                        at: h.at,
                        by: person(&h.by)?,
                        from: h.from.clone(),
                        to: h.to.clone(),
                    })
                })
                .collect::<Result<_, CampaignsError>>()?,
            created_at: e.created_at,
            version: e.version,
        })
    }

    async fn spend_entry_view(&self, e: &SpendRow) -> Result<SpendEntry, CampaignsError> {
        let stored: Vec<Stored> = serde_json::from_value(e.history.clone()).map_err(unavailable)?;
        let mut ids: Vec<Uuid> = vec![e.created_by];
        ids.extend(stored.iter().map(|h| h.by));
        let people = self.user_refs(ids).await?;
        self.spend_view(e, &people)
    }

    pub(crate) async fn spend_in(&self, cx: &Ctx, key: &str) -> Result<SpendSummary, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let rows = repo::spend_entries(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let mut ids: Vec<Uuid> = rows.iter().map(|e| e.created_by).collect();
        for e in &rows {
            let stored: Vec<Stored> =
                serde_json::from_value(e.history.clone()).map_err(unavailable)?;
            ids.extend(stored.iter().map(|h| h.by));
        }
        let people = self.user_refs(ids).await?;
        let items = rows
            .iter()
            .map(|e| self.spend_view(e, &people))
            .collect::<Result<Vec<_>, _>>()?;
        let company = self.company_currency(row.guard().project).await?;
        let mut spent: Option<i64> = None;
        let mut other_currency_rows = 0_u32;
        for e in &rows {
            if e.currency == company {
                spent = Some(spent.unwrap_or_default().saturating_add(e.amount_minor));
            } else {
                other_currency_rows = other_currency_rows.saturating_add(1);
            }
        }
        let planned = match (row.budget_planned_minor, &row.budget_currency) {
            (Some(amount_minor), Some(currency)) => Some(Money {
                amount_minor,
                currency: currency.clone(),
            }),
            _ => None,
        };
        let burn = spent.map(|spent_minor| Burn {
            currency: company.clone(),
            spent_minor,
            planned_minor: planned
                .as_ref()
                .filter(|p| p.currency == company)
                .map(|p| p.amount_minor),
        });
        let total = spent.map(|amount_minor| Money {
            amount_minor,
            currency: company.clone(),
        });
        Ok(SpendSummary {
            items,
            total,
            budget_planned: planned,
            burn,
            other_currency_rows,
        })
    }

    pub(crate) async fn add_spend_in(
        &self,
        cx: &Ctx,
        key: &str,
        entry: NewSpend,
    ) -> Result<SpendEntry, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        refuse_agent(cx)?;
        let prepared = std::sync::Arc::new(prep_spend(&entry)?);
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let row = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, prepared) = (s.clone(), caller.clone(), key.clone(), prepared.clone());
            Box::pin(async move { s.insert_spend_tx(tx, &cx, &key, &prepared).await })
        })
        .await?;
        Ok(self.spend_entry_view(&row).await?)
    }

    /// Records a prepared manual entry in the caller's transaction (the direct path and the
    /// `campaigns.spend` proposal's apply).
    pub(crate) async fn insert_spend_tx(
        &self,
        tx: &mut wrapt_db::Tx,
        cx: &Ctx,
        key: &str,
        p: &PreparedSpend,
    ) -> Result<SpendRow, Failure> {
        let (campaign, _) = self.writable(tx, cx, key).await?;
        let project = campaign.guard().project;
        crate::lead_repo::lock_money_shared(tx, project).await?;
        // The persistence boundary: an approved proposal is checked against the project's
        // currency as it stands now, so a change since it was proposed applies nothing.
        currency_is(&self.company_currency(project).await?, &p.currency)?;
        let e = SpendRow {
            id: Uuid::now_v7(),
            spent_on: p.date,
            amount_minor: p.amount_minor,
            currency: p.currency.clone(),
            channel: p.channel.clone(),
            note: p.note.clone(),
            invoice_url: p.invoice_url.clone(),
            source: "manual".to_owned(),
            history: json!([]),
            version: Version::INITIAL,
            created_by: cx.actor().user_id().as_uuid(),
            created_at: cx.now(),
        };
        repo::insert_spend(tx, campaign.id, &e).await?;
        self.emit(
            tx,
            "campaigns.spend.recorded",
            &campaign,
            &SpendRecordedV1 {
                id: e.id,
                amount_minor: e.amount_minor,
                currency: e.currency.clone(),
                imported_from: None,
            },
            facets(&campaign.status, &campaign.kind),
        )
        .await?;
        Ok(e)
    }

    pub(crate) async fn edit_spend_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        patch: SpendPatch,
        expected: Option<Version>,
    ) -> Result<SpendEntry, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        refuse_agent(cx)?;
        let amount = patch
            .amount
            .as_ref()
            .map(|m| money(m, "/amount"))
            .transpose()?;
        let channel = patch
            .channel
            .as_deref()
            .map(|c| text(c, MAX_FIELD, "/channel"))
            .transpose()?;
        let note = patch
            .note
            .as_deref()
            .map(|n| text(n, MAX_NOTE, "/note"))
            .transpose()?;
        let invoice_url = match &patch.invoice_url {
            Some(Some(u)) => Some(Some(invoice(u)?)),
            Some(None) => Some(None),
            None => None,
        };
        // An administrator may correct a closed campaign's entry only to align its currency.
        let amount_only = patch
            == SpendPatch {
                amount: patch.amount.clone(),
                ..SpendPatch::default()
            };
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let row = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            let (amount, channel, note, invoice_url, date) = (
                amount.clone(),
                channel.clone(),
                note.clone(),
                invoice_url.clone(),
                patch.date,
            );
            Box::pin(async move {
                let (campaign, _) = s.writable_in_any_state(tx, &cx, &key).await?;
                let old = repo::spend_entry(tx, campaign.id, id, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                // An imported entry changes only through the import (plan D6).
                refuse_imported(&old)?;
                let project = campaign.guard().project;
                if let Err(closed) = require_open(&campaign) {
                    let aligning = amount_only
                        && amount.is_some()
                        && is_admin(&cx)
                        && old.currency != s.company_currency(project).await?;
                    if !aligning {
                        return Err(closed.into());
                    }
                }
                check_version(expected, old.version)?;
                let mut e = old.clone();
                if let Some(d) = date {
                    e.spent_on = d;
                }
                if let Some((minor, currency)) = amount {
                    crate::lead_repo::lock_money_shared(tx, project).await?;
                    currency_is(&s.company_currency(project).await?, &currency)?;
                    e.amount_minor = minor;
                    e.currency = currency;
                }
                if let Some(c) = channel {
                    e.channel = c;
                }
                if let Some(n) = note {
                    e.note = n;
                }
                if let Some(u) = invoice_url {
                    e.invoice_url = u;
                }
                let fields = |r: &SpendRow| {
                    json!({
                        "date": r.spent_on, "amount_minor": r.amount_minor, "currency": r.currency,
                        "channel": r.channel, "note": r.note, "invoice_url": r.invoice_url,
                    })
                };
                let (before, after) = (fields(&old), fields(&e));
                let mut from = serde_json::Map::new();
                let mut to = serde_json::Map::new();
                let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
                for k in [
                    "date",
                    "amount_minor",
                    "currency",
                    "channel",
                    "note",
                    "invoice_url",
                ] {
                    if before[k] != after[k] {
                        from.insert(k.to_owned(), before[k].clone());
                        to.insert(k.to_owned(), after[k].clone());
                        // The note's text never leaves the table through an event.
                        let c = if k == "note" {
                            FieldChange {
                                from: json!("changed"),
                                to: json!("changed"),
                            }
                        } else {
                            FieldChange {
                                from: before[k].clone(),
                                to: after[k].clone(),
                            }
                        };
                        changes.insert(k.to_owned(), c);
                    }
                }
                if changes.is_empty() {
                    return Ok(old);
                }
                let mut history: Vec<Stored> =
                    serde_json::from_value(old.history.clone()).map_err(unavailable)?;
                history.push(Stored {
                    at: cx.now(),
                    by: cx.actor().user_id().as_uuid(),
                    from: Value::Object(from),
                    to: Value::Object(to),
                });
                e.history = serde_json::to_value(history).map_err(unavailable)?;
                e.version = next_version(old.version)?;
                repo::save_spend(tx, &e, cx.now()).await?;
                s.emit(
                    tx,
                    "campaigns.spend.updated",
                    &campaign,
                    &SpendUpdatedV1 {
                        id,
                        changes,
                        imported_from: None,
                    },
                    facets(&campaign.status, &campaign.kind),
                )
                .await?;
                Ok(e)
            })
        })
        .await?;
        Ok(self.spend_entry_view(&row).await?)
    }

    pub(crate) async fn delete_spend_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        refuse_agent(cx)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let old = repo::spend_entry(tx, campaign.id, id, true)
                    .await?
                    .ok_or(CampaignsError::NotFound)?;
                refuse_imported(&old)?;
                repo::delete_spend(tx, id).await?;
                s.emit(
                    tx,
                    "campaigns.spend.deleted",
                    &campaign,
                    &SpendDeletedV1 {
                        id,
                        imported_from: None,
                    },
                    facets(&campaign.status, &campaign.kind),
                )
                .await?;
                Ok(())
            })
        })
        .await
    }
}
