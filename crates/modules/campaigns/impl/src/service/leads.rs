//! The lead list, manual links and retraction (CM3a, plan decisions 4 and 15, ADR-0105 "How
//! totals reconcile"). The list is the union of the persons the analytics membership read
//! reports and the stored links; a person is one row, whatever bases they have. A retraction
//! writes a suppression when there is no link to retract, and survives replays and merges.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_campaigns_api::{
    Basis, CampaignsError, Lead, LeadBasis, LeadCompany, LeadEvidence, LeadLinkedV1, LeadModel,
    LeadPerson, LeadUnlinkedV1, LeadsQuery, NewLead, RetractLead, UserRef,
};
use wrapt_core::page::{Cursor, Limit, Page};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;

use super::measurement::Inputs;
use super::write::agent_direct;
use super::{Failure, Service, in_tx, invalid, is_agent, unavailable};
use crate::events::facets;
use crate::lead_repo::{self, LeadRow};
use crate::ports::{PersonBrief, TouchedPerson};
use crate::repo::{self, CampaignRow};

const MAX_FIELD: usize = 2000;

pub(crate) fn person_key_ok(key: &str) -> bool {
    key.strip_prefix("P-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 18 && n.bytes().all(|b| b.is_ascii_digit()))
}

fn company_key_ok(key: &str) -> bool {
    key.strip_prefix("C-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 18 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The evidence of a manual link, trimmed; at least one field is required.
fn clean_evidence(e: &LeadEvidence) -> Result<Value, CampaignsError> {
    let mut out = Map::new();
    for (name, value) in [("text", &e.text), ("url", &e.url), ("quote", &e.quote)] {
        let Some(v) = value.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
            continue;
        };
        if v.chars().count() > MAX_FIELD {
            return Err(invalid(
                &format!("/evidence/{name}"),
                "The evidence is at most 2000 characters.",
            ));
        }
        if name == "url"
            && !((v.starts_with("https://") || v.starts_with("http://"))
                && !v.chars().any(char::is_whitespace))
        {
            return Err(invalid(
                "/evidence/url",
                "The address is an http or https address.",
            ));
        }
        out.insert(name.to_owned(), Value::String(v.to_owned()));
    }
    if out.is_empty() {
        return Err(CampaignsError::EvidenceRequired);
    }
    Ok(Value::Object(out))
}

fn evidence_of(v: &Value) -> Option<LeadEvidence> {
    let text = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_owned);
    let e = LeadEvidence {
        text: text("text"),
        url: text("url"),
        quote: text("quote"),
    };
    (e.text.is_some() || e.url.is_some() || e.quote.is_some()).then_some(e)
}

fn models_of(touched: &[&TouchedPerson], suppressed: bool) -> Vec<LeadModel> {
    let mut set: BTreeSet<u8> = BTreeSet::new();
    // The models are the analytics membership's alone: a stored row keeps the evidence and the
    // suppression, but what it once credited may lie outside the lookback now (ADR-0105).
    if !suppressed {
        for p in touched {
            if p.sourced {
                set.insert(0);
            }
            if p.influenced {
                set.insert(1);
            }
            if p.last_non_direct {
                set.insert(2);
            }
        }
    }
    set.into_iter()
        .map(|i| match i {
            0 => LeadModel::Sourced,
            1 => LeadModel::Influenced,
            _ => LeadModel::LastNonDirect,
        })
        .collect()
}

/// One lead from a person's link rows and analytics touches.
pub(crate) fn build_lead(
    person: &str,
    rows: &[&LeadRow],
    touched: &[&TouchedPerson],
    users: &HashMap<Uuid, UserRef>,
) -> Lead {
    let touch_rows: Vec<&&LeadRow> = rows.iter().filter(|r| r.basis == "touch").collect();
    let suppressed = !touch_rows.is_empty() && touch_rows.iter().all(|r| r.retracted_at.is_some());
    let mut bases: Vec<LeadBasis> = rows
        .iter()
        .filter_map(|r| {
            Some(LeadBasis {
                basis: Basis::parse(&r.basis)?,
                link_id: None,
                evidence: evidence_of(&r.evidence),
                created_by: r.created_by.and_then(|u| users.get(&u).cloned()),
                at: r.created_at,
                retracted_at: r.retracted_at,
                retract_reason: r.retract_reason.clone(),
            })
        })
        .collect();
    if touch_rows.is_empty()
        && let Some(first) = touched.iter().map(|p| p.first_touch_at).min()
    {
        bases.insert(
            0,
            LeadBasis {
                basis: Basis::Touch,
                link_id: None,
                evidence: None,
                created_by: None,
                at: first,
                retracted_at: None,
                retract_reason: None,
            },
        );
    }
    let active =
        rows.iter().any(|r| r.retracted_at.is_none()) || (!touched.is_empty() && !suppressed);
    let firsts = rows
        .iter()
        .filter(|r| r.retracted_at.is_none())
        .filter_map(|r| r.first_touch_at)
        .chain(touched.iter().map(|p| p.first_touch_at));
    let lasts = rows
        .iter()
        .filter(|r| r.retracted_at.is_none())
        .filter_map(|r| r.last_touch_at)
        .chain(touched.iter().map(|p| p.last_touch_at));
    Lead {
        person_key: person.to_owned(),
        person: None,
        company: None,
        bases,
        models: models_of(touched, suppressed),
        first_touch_at: firsts.min(),
        last_touch_at: lasts.max(),
        touch_count: touched
            .iter()
            .map(|p| i64::try_from(p.touch_count).unwrap_or(i64::MAX))
            .sum(),
        retracted: !active,
    }
}

fn with_brief(mut lead: Lead, brief: Option<PersonBrief>) -> Lead {
    if let Some(b) = brief {
        lead.person = Some(LeadPerson { name: b.name });
        lead.company = b.company.map(|(key, name)| LeadCompany { key, name });
    }
    lead
}

/// Evidence and retraction reasons name people: they are shown with `dc:crm.pii` only.
fn mask_identity(cx: &Ctx, mut lead: Lead) -> Lead {
    if !cx.principal().data_classes.contains(DataClass::CrmPii) {
        for b in &mut lead.bases {
            b.evidence = None;
            b.retract_reason = None;
        }
    }
    lead
}

fn offset_of(cursor: Option<&str>) -> Result<usize, CampaignsError> {
    match cursor {
        None => Ok(0),
        Some(c) => c
            .strip_prefix('o')
            .and_then(|n| n.parse::<usize>().ok())
            .ok_or_else(|| invalid("/cursor", "The cursor is not one this list issued.")),
    }
}

impl Service {
    /// Emits `campaigns.lead.linked`.
    pub(crate) async fn emit_linked(
        &self,
        tx: &mut Tx,
        row: &CampaignRow,
        person: &str,
        basis: Basis,
        models: &[LeadModel],
    ) -> Result<(), Failure> {
        self.emit(
            tx,
            "campaigns.lead.linked",
            row,
            &LeadLinkedV1 {
                campaign: row.key(),
                person: person.to_owned(),
                basis,
                models: models.to_vec(),
            },
            facets(&row.status, &row.kind),
        )
        .await
    }

    async fn users_of(&self, rows: &[LeadRow]) -> Result<HashMap<Uuid, UserRef>, CampaignsError> {
        let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.created_by).collect();
        self.user_refs(ids).await
    }

    /// One person's lead as the list shows them, from stored links only.
    async fn lead_of_person(
        &self,
        cx: &Ctx,
        campaign: &CampaignRow,
        person: &str,
    ) -> Result<Lead, Failure> {
        let mut tx = self.begin_read(cx).await?;
        let rows = lead_repo::lead_rows_of(&mut tx, campaign.id, person).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let users = self.users_of(&rows).await?;
        let refs: Vec<&LeadRow> = rows.iter().collect();
        let brief = self.deps.keys.person_brief(cx, person).await.ok().flatten();
        Ok(mask_identity(
            cx,
            with_brief(build_lead(person, &refs, &[], &users), brief),
        ))
    }

    pub(crate) async fn leads_in(
        &self,
        cx: &Ctx,
        key: &str,
        query: LeadsQuery,
    ) -> Result<Page<Lead>, Failure> {
        let limit = match query.limit {
            None => Limit::DEFAULT,
            Some(n) => Limit::new(n).map_err(|_| invalid("/limit", "The limit is 1 to 200."))?,
        };
        let offset = offset_of(query.cursor.as_deref())?;
        let inp = self.load_inputs(cx, key).await?;
        let part = self.goal_part(cx, &inp).await;
        let people: Vec<TouchedPerson> = part.eval.and_then(|e| e.touched).unwrap_or_default();
        let lead_list = self.lead_list(&inp, &people).await?;
        let mut matching: Vec<Lead> = lead_list
            .into_iter()
            .filter(|l| query.include_retracted || !l.retracted)
            .filter(|l| {
                query.basis.is_none_or(|b| {
                    l.bases.iter().any(|x| {
                        x.basis == b && (query.include_retracted || x.retracted_at.is_none())
                    })
                })
            })
            .filter(|l| query.model.is_none_or(|m| l.models.contains(&m)))
            .collect();
        matching.sort_by(|a, b| {
            b.last_touch_at
                .cmp(&a.last_touch_at)
                .then_with(|| a.person_key.cmp(&b.person_key))
        });
        let take = usize::from(limit.get());
        let more = matching.len() > offset + take;
        let mut page: Vec<Lead> = matching.into_iter().skip(offset).take(take).collect();
        for lead in &mut page {
            let brief = self
                .deps
                .keys
                .person_brief(cx, &lead.person_key)
                .await
                .ok()
                .flatten();
            *lead = mask_identity(cx, with_brief(lead.clone(), brief));
        }
        Ok(Page::new(
            page,
            more.then(|| Cursor::new(format!("o{}", offset + take))),
        ))
    }

    /// Every person on the list, retracted ones included, in no order.
    async fn lead_list(
        &self,
        inp: &Inputs,
        people: &[TouchedPerson],
    ) -> Result<Vec<Lead>, Failure> {
        let mut rows: BTreeMap<&str, Vec<&LeadRow>> = BTreeMap::new();
        for r in &inp.leads {
            rows.entry(r.person_key.as_str()).or_default().push(r);
        }
        let mut touched: BTreeMap<&str, Vec<&TouchedPerson>> = BTreeMap::new();
        for p in people {
            if let Some(k) = p.person_key.as_deref() {
                touched.entry(k).or_default().push(p);
            }
        }
        let keys: BTreeSet<&str> = rows.keys().chain(touched.keys()).copied().collect();
        let users = self.users_of(&inp.leads).await?;
        Ok(keys
            .into_iter()
            .map(|k| {
                build_lead(
                    k,
                    rows.get(k).map_or(&[][..], Vec::as_slice),
                    touched.get(k).map_or(&[][..], Vec::as_slice),
                    &users,
                )
            })
            .collect())
    }

    pub(crate) async fn add_lead_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewLead,
    ) -> Result<Lead, Failure> {
        self.enabled(cx)?;
        super::crm_gate(self.deps.keys.as_ref())?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if !matches!(input.basis, None | Some(Basis::Manual)) {
            return Err(invalid("/basis", "Only a manual link is written by hand.").into());
        }
        let evidence = clean_evidence(&input.evidence)?;
        if !person_key_ok(&input.person_key) {
            return Err(invalid("/person_key", "A person key looks like P-12.").into());
        }
        if let Some(c) = &input.company_key {
            if !company_key_ok(c) {
                return Err(invalid("/company_key", "A company key looks like C-12.").into());
            }
            if !self
                .deps
                .keys
                .company_exists(cx, c)
                .await
                .map_err(unavailable)?
            {
                return Err(invalid("/company_key", "The company does not exist.").into());
            }
        }
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let erased = self
            .deps
            .erasure
            .is_erased(cx, &input.person_key)
            .await
            .map_err(unavailable)?;
        if erased {
            return Err(CampaignsError::PersonErased.into());
        }
        let person = self
            .deps
            .keys
            .canonical_person(cx, &input.person_key)
            .await
            .map_err(unavailable)?
            .ok_or(CampaignsError::UnknownPerson)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let company = input.company_key.clone();
        let (campaign, person) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            let (person, company, evidence) = (person.clone(), company.clone(), evidence.clone());
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                lead_repo::lock_person(tx, &person).await?;
                if lead_repo::locally_erased(tx, std::slice::from_ref(&person)).await? {
                    return Err(CampaignsError::PersonErased.into());
                }
                let rows = lead_repo::lead_rows_of(tx, row.id, &person).await?;
                if rows
                    .iter()
                    .any(|r| r.basis == "manual" && r.retracted_at.is_none())
                {
                    return Err(CampaignsError::LeadExists.into());
                }
                lead_repo::insert_lead(
                    tx,
                    &LeadRow {
                        id: Uuid::now_v7(),
                        campaign_id: row.id,
                        person_key: person.clone(),
                        company_key: company,
                        basis: "manual".to_owned(),
                        models: Vec::new(),
                        evidence,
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
                s.emit_linked(tx, &row, &person, Basis::Manual, &[]).await?;
                Ok((row, person))
            })
        })
        .await?;
        self.lead_of_person(cx, &campaign, &person).await
    }

    pub(crate) async fn retract_lead_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: RetractLead,
    ) -> Result<Lead, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let reason = input.reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > MAX_FIELD {
            return Err(invalid(
                "/reason",
                "The reason is required, at most 2000 characters.",
            )
            .into());
        }
        if !person_key_ok(&input.person_key) {
            return Err(invalid("/person_key", "A person key looks like P-12.").into());
        }
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        if self
            .deps
            .erasure
            .is_erased(cx, &input.person_key)
            .await
            .map_err(unavailable)?
        {
            return Err(CampaignsError::PersonErased.into());
        }
        // A merged person's links live on the survivor; an unknown key is kept as given.
        let person = self
            .deps
            .keys
            .canonical_person(cx, &input.person_key)
            .await
            .map_err(unavailable)?
            .unwrap_or_else(|| input.person_key.clone());
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let basis = input.basis;
        let (campaign, person) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, person, reason) = (
                s.clone(),
                caller.clone(),
                key.clone(),
                person.clone(),
                reason.clone(),
            );
            Box::pin(async move {
                let (row, _) = s.writable(tx, &cx, &key).await?;
                lead_repo::lock_person(tx, &person).await?;
                if lead_repo::locally_erased(tx, std::slice::from_ref(&person)).await? {
                    return Err(CampaignsError::PersonErased.into());
                }
                let rows = lead_repo::lead_rows_of(tx, row.id, &person).await?;
                let same = |r: &&LeadRow| r.basis == basis.as_str();
                let now: Timestamp = cx.now();
                let me = cx.actor().user_id().as_uuid();
                if let Some(active) = rows.iter().filter(same).find(|r| r.retracted_at.is_none()) {
                    let mut r = active.clone();
                    r.retracted_at = Some(now);
                    r.retracted_by = Some(me);
                    r.retract_reason = Some(reason.clone());
                    lead_repo::save_lead(tx, &r).await?;
                } else if rows.iter().filter(same).any(|r| r.retracted_at.is_some()) {
                    // Already retracted: nothing changes and nothing is emitted.
                    return Ok((row, person));
                } else {
                    lead_repo::insert_lead(
                        tx,
                        &LeadRow {
                            id: Uuid::now_v7(),
                            campaign_id: row.id,
                            person_key: person.clone(),
                            company_key: None,
                            basis: basis.as_str().to_owned(),
                            models: Vec::new(),
                            evidence: json!({}),
                            created_by: Some(me),
                            created_at: now,
                            first_touch_at: None,
                            last_touch_at: None,
                            retracted_at: Some(now),
                            retracted_by: Some(me),
                            retract_reason: Some(reason.clone()),
                        },
                    )
                    .await?;
                }
                s.emit(
                    tx,
                    "campaigns.lead.unlinked",
                    &row,
                    &LeadUnlinkedV1 {
                        campaign: row.key(),
                        person: person.clone(),
                        basis,
                        reason: reason.clone(),
                    },
                    facets(&row.status, &row.kind),
                )
                .await?;
                Ok((row, person))
            })
        })
        .await?;
        self.lead_of_person(cx, &campaign, &person).await
    }
}
