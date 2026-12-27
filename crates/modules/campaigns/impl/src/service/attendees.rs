//! The event attendee import (CM7a plan 2.4, decisions D3 and review B1, M7): the people of a CSV
//! who are in the CRM, matched by exact email, get an `event_import` lead link. Nothing about an
//! unmatched attendee is stored: such rows are only returned to the caller. Only the
//! `event_import` basis is deduplicated; a retracted import link stays retracted.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;
use uuid::Uuid;
use wrapt_campaigns_api::{
    Basis, CampaignAttendeeImport, CampaignAttendeeInvalid, CampaignAttendeeInvalidReason,
    CampaignAttendeePerson, CampaignAttendeeSuggestion, CampaignImportAttendees, CampaignUpdatedV1,
    CampaignsError, FieldChange,
};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;

use super::write::agent_direct;
use super::{Failure, Service, in_tx, invalid, is_agent, require_row, unavailable};
use crate::attendee_csv::{self, AGENT_MAX_ROWS, CsvError, MAX_ROWS};
use crate::events::facets;
use crate::lead_repo::{self, LeadRow};
use crate::leads::{RowState, WriteDecision, write_decision};
use crate::ports::EmailLookup;
use crate::repo;

const MAX_LABEL: usize = 200;

fn csv_error(e: CsvError) -> CampaignsError {
    invalid(
        "/csv",
        match e {
            CsvError::TooLarge => "The file is at most 1 MiB.",
            CsvError::NoHeader => "The file needs a header row.",
            CsvError::NoEmailColumn => "The header needs an email column.",
            CsvError::Unterminated => "A quoted field is not closed.",
            CsvError::TooManyRows => "At most 2000 rows.",
        },
    )
}

/// One person to link, with the rows of the file that named them.
struct Match {
    row: u32,
    key: String,
    name: String,
}

/// An import's result as counts only (plan amendment A2): what the tool returns and what the
/// request row stores, built in one place so the two are equal.
#[allow(clippy::too_many_arguments)]
pub(crate) fn counts_result(
    campaign: &str,
    dry_run: bool,
    rows: u32,
    counts: [usize; 5],
    erased: u32,
) -> serde_json::Value {
    let [linked, already_linked, retracted, suggested, invalid] = counts;
    json!({
        "status": "applied",
        "campaign": campaign,
        "dry_run": dry_run,
        "rows": rows,
        "linked": linked,
        "already_linked": already_linked,
        "retracted": retracted,
        "suggested": suggested,
        "invalid": invalid,
        "erased": erased,
    })
}

impl Service {
    pub(crate) async fn import_attendees_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: CampaignImportAttendees,
    ) -> Result<CampaignAttendeeImport, Failure> {
        self.enabled(cx)?;
        super::people_lookup_gate(
            self.deps.keys.as_ref(),
            self.deps.person_by_email.as_ref(),
            cx,
        )
        .await?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let label = input.source_label.trim().to_owned();
        if label.is_empty() || label.chars().count() > MAX_LABEL {
            return Err(invalid("/source_label", "Give 1 to 200 characters.").into());
        }
        let url = input
            .url
            .as_deref()
            .map(str::trim)
            .filter(|u| !u.is_empty())
            .map(str::to_owned);
        if let Some(u) = &url
            && !((u.starts_with("https://") || u.starts_with("http://"))
                && !u.chars().any(char::is_whitespace)
                && u.chars().count() <= 2000)
        {
            return Err(invalid("/url", "The address is an http or https address.").into());
        }
        let parsed = attendee_csv::parse(&input.csv, MAX_ROWS).map_err(csv_error)?;
        // The agent ceiling is checked before anything is read or written.
        if is_agent(cx) && parsed.len() > AGENT_MAX_ROWS {
            return Err(CampaignsError::AgentBatchTooLarge.into());
        }

        // The campaign must be readable (not found otherwise) before the data class is asked.
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        tx.rollback().await.map_err(Failure::from)?;
        require_row(cx, wrapt_authz::Action::Write, &row.guard())?;
        self.project_writable(cx, row.guard().project).await?;
        if !cx.principal().data_classes.contains(DataClass::CrmPii) {
            return Err(CampaignsError::Forbidden.into());
        }
        if is_agent(cx) {
            agent_direct(cx)?;
        }

        // Classify the rows: invalid, duplicates in the file, then the CRM lookup.
        let mut invalid_rows = Vec::new();
        let mut seen = BTreeSet::new();
        let mut matches: Vec<Match> = Vec::new();
        let mut suggested = Vec::new();
        let mut erased_addresses = 0_u32;
        for r in &parsed {
            let reason = if r.email.is_empty() {
                Some(CampaignAttendeeInvalidReason::MissingEmail)
            } else if !attendee_csv::plausible_email(&r.email) {
                Some(CampaignAttendeeInvalidReason::BadEmail)
            } else if !seen.insert(r.email.to_lowercase()) {
                Some(CampaignAttendeeInvalidReason::DuplicateInFile)
            } else {
                None
            };
            if let Some(reason) = reason {
                invalid_rows.push(CampaignAttendeeInvalid { row: r.row, reason });
                continue;
            }
            match self
                .deps
                .person_by_email
                .find_in(cx, &r.email, Some(repo::project_of(row.project_id)))
                .await
                .map_err(unavailable)?
            {
                EmailLookup::Found(m) => matches.push(Match {
                    row: r.row,
                    key: m.key,
                    name: m.name,
                }),
                EmailLookup::Erased => erased_addresses += 1,
                EmailLookup::Invalid => invalid_rows.push(CampaignAttendeeInvalid {
                    row: r.row,
                    reason: CampaignAttendeeInvalidReason::BadEmail,
                }),
                EmailLookup::NotFound => suggested.push(CampaignAttendeeSuggestion {
                    row: r.row,
                    email: r.email.clone(),
                    name: r.name.clone(),
                }),
            }
        }
        let mut erased = BTreeSet::new();
        for m in &matches {
            if self
                .deps
                .erasure
                .is_erased(cx, &m.key)
                .await
                .map_err(unavailable)?
            {
                erased.insert(m.key.clone());
            }
        }
        let mut evidence = serde_json::Map::new();
        evidence.insert("text".into(), json!(format!("Attendee of {label}")));
        if let Some(u) = &url {
            evidence.insert("url".into(), json!(u));
        }
        let evidence = serde_json::Value::Object(evidence);

        let dry = input.dry_run;
        let rows_total = u32::try_from(parsed.len()).unwrap_or(u32::MAX);
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        // What the transaction needs to store the call's counts with the links.
        let (suggested_n, invalid_n) = (suggested.len(), invalid_rows.len());
        let matches = std::sync::Arc::new(matches);
        let erased = std::sync::Arc::new(erased);
        let outcome = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, evidence) = (s.clone(), caller.clone(), key.clone(), evidence.clone());
            let (matches, erased) = (matches.clone(), erased.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                let mut linked = Vec::new();
                let mut already = Vec::new();
                let mut retracted = Vec::new();
                let mut erased_rows = 0_u32;
                // Persons in key order, so concurrent imports lock in the same order.
                let mut by_person: BTreeMap<&str, Vec<&Match>> = BTreeMap::new();
                for m in matches.iter() {
                    by_person.entry(m.key.as_str()).or_default().push(m);
                }
                for (person, named) in by_person {
                    let first = named[0];
                    let person_of = |m: &Match| CampaignAttendeePerson {
                        row: m.row,
                        person_key: person.to_owned(),
                        name: m.name.clone(),
                    };
                    // The lock first: an erasure holding it commits its tombstone before this
                    // check reads it (as the manual lead writer does).
                    lead_repo::lock_person(tx, person).await?;
                    let is_erased = erased.contains(person) || {
                        lead_repo::locally_erased(tx, &[person.to_owned()]).await?
                    };
                    if is_erased {
                        erased_rows += u32::try_from(named.len()).unwrap_or(u32::MAX);
                        continue;
                    }
                    let rows = lead_repo::lead_rows_of(tx, row.id, person).await?;
                    let states: Vec<RowState> = rows
                        .iter()
                        .filter_map(|r| {
                            Some(RowState {
                                basis: Basis::parse(&r.basis)?,
                                retracted: r.retracted_at.is_some(),
                            })
                        })
                        .collect();
                    match write_decision(false, &states, Basis::EventImport) {
                        WriteDecision::Insert => {
                            if !dry {
                                lead_repo::insert_lead(
                                    tx,
                                    &LeadRow {
                                        id: Uuid::now_v7(),
                                        campaign_id: row.id,
                                        person_key: person.to_owned(),
                                        company_key: None,
                                        basis: Basis::EventImport.as_str().to_owned(),
                                        models: Vec::new(),
                                        evidence: evidence.clone(),
                                        created_by: Some(cx.actor().user_id().as_uuid()),
                                        created_at: cx.now(),
                                        first_touch_at: None,
                                        last_touch_at: None,
                                        retracted_at: None,
                                        retracted_by: None,
                                        retract_reason: None,
                                    },
                                )
                                .await?;
                                s.emit_linked(tx, &row, person, Basis::EventImport, &[])
                                    .await?;
                            }
                            linked.push(person_of(first));
                            // The same person named again by another address.
                            already.extend(named[1..].iter().map(|m| person_of(m)));
                        }
                        WriteDecision::UpdateActive => {
                            already.extend(named.iter().map(|m| person_of(m)));
                        }
                        WriteDecision::Suppressed => {
                            retracted.extend(named.iter().map(|m| person_of(m)));
                        }
                        WriteDecision::Erased => erased_rows += 1,
                    }
                }
                if !dry && !linked.is_empty() {
                    let counts = json!({
                        "linked": linked.len(),
                        "already_linked": already.len(),
                        "retracted": retracted.len(),
                    });
                    let mut changes = BTreeMap::new();
                    changes.insert(
                        "attendee_import".to_owned(),
                        FieldChange {
                            from: serde_json::Value::Null,
                            to: counts,
                        },
                    );
                    s.emit(
                        tx,
                        "campaigns.campaign.updated",
                        &row,
                        &CampaignUpdatedV1 {
                            changes,
                            ..CampaignUpdatedV1::default()
                        },
                        facets(&row.status, &row.kind),
                    )
                    .await?;
                }
                // A tool call's counts are stored with the links, so a lost response is replayed.
                s.record_effect(tx, &cx, || {
                    counts_result(
                        &row.key(),
                        dry,
                        rows_total,
                        [
                            linked.len(),
                            already.len(),
                            retracted.len(),
                            suggested_n,
                            invalid_n,
                        ],
                        erased_rows.saturating_add(erased_addresses),
                    )
                })
                .await?;
                Ok((linked, already, retracted, erased_rows))
            })
        })
        .await?;
        let (mut linked, mut already_linked, mut retracted, erased) = outcome;
        for list in [&mut linked, &mut already_linked, &mut retracted] {
            list.sort_by_key(|p| p.row);
        }
        Ok(CampaignAttendeeImport {
            dry_run: dry,
            rows: rows_total,
            linked,
            already_linked,
            retracted,
            suggested,
            invalid: invalid_rows,
            erased: erased.saturating_add(erased_addresses),
        })
    }
}
