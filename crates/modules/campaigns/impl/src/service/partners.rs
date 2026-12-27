//! Partners (plan `2026-11-02-campaigns-partners.md`): a CRM person on one campaign with a
//! pipeline stage, what we gave and what we got, and a tracked link. Every mutation runs under the
//! campaign's row lock (so the unique person rule needs no retry), refuses a closed campaign and
//! writes a dated, attributed history row. Agents write directly except where the plan refuses
//! them (recording access, deleting, moving into `access_granted`).

use std::collections::{BTreeMap, HashMap};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    Access, AccessInput, AccessProposal, CampaignsError, Deliverable, DeliverableInput,
    DeliverableStatus, Money, MoveStage, NewPartner, NewPartnerLink, NewTrackedLink, Partner,
    PartnerCampaign, PartnerChange, PartnerCompanyRef, PartnerDetail, PartnerEvent,
    PartnerEventKind, PartnerFeedback, PartnerFieldChange, PartnerLink, PartnerLinkResult,
    PartnerPage, PartnerPatch, PartnerPersonRef, PartnerQuery, PartnerStage, PartnerTraffic,
    PartnerUpdatedV1, PartnersService, ProposalRef, Reach, UserRef,
};
use wrapt_core::{Ctx, Date, Version};
use wrapt_db::{Transient, Tx};
use wrapt_graph::{Access as GraphAccess, GraphError, LinkKey, LinkSource, NewLink};

use super::gate::AuditOutcome;
use super::reads::may_identify;
use super::write::{agent_direct, check_version, money};
use super::{
    Failure, Service, in_tx, invalid, is_agent, next_version, require_open, require_row, role_of,
    unavailable,
};
use crate::CampaignsDeps;
use crate::apply::ledger;
use crate::events::facets;
use crate::partner_repo::{self as prepo, EventRow, PartnerRow};
use crate::ports::{EnsurePartnerPerson, PeopleError};
use crate::repo::{self, CampaignRow};
use crate::windows::{date_of, plus_days};

const MAX_OUTLET: usize = 200;
const MAX_URL: usize = 2048;
const MAX_NOTES: usize = 5000;
const MAX_NOTE: usize = 500;
const MAX_DELIVERABLES: usize = 20;
const DEFAULT_PAGE: u32 = 100;
const MAX_PAGE: u32 = 200;
const MAX_LEAD_PERSONS: i64 = 20;
const ERASED: &str = "Erased partner";
const UNKNOWN_PERSON: &str = "Unknown person";
/// The ledger operation of [`apply_record_access`].
pub(crate) const RECORD_ACCESS_OP: &str = "partner.record_access";

pub(crate) fn trimmed(v: &str, max: usize, pointer: &str) -> Result<String, CampaignsError> {
    let v = v.trim();
    if v.chars().count() > max {
        return Err(invalid(pointer, "The text is too long."));
    }
    Ok(v.to_owned())
}

fn http_url(v: &str, pointer: &str) -> Result<String, CampaignsError> {
    let v = v.trim();
    let ok = (v.starts_with("https://") || v.starts_with("http://"))
        && v.len() <= MAX_URL
        && !v.chars().any(char::is_whitespace);
    if !ok {
        return Err(invalid(pointer, "Use an http or https address."));
    }
    Ok(v.to_owned())
}

pub(crate) fn stage_of(p: &PartnerRow) -> Result<PartnerStage, CampaignsError> {
    PartnerStage::parse(&p.stage).ok_or_else(|| unavailable("partner stage"))
}

pub(crate) fn stored<T: for<'de> Deserialize<'de>>(v: &Value) -> Result<T, CampaignsError> {
    serde_json::from_value(v.clone()).map_err(unavailable)
}

pub(crate) fn change(field: &str, from: Value, to: Value) -> PartnerFieldChange {
    PartnerFieldChange {
        field: field.to_owned(),
        from,
        to,
    }
}

/// A field whose value is free text: only the fact of the change is published.
fn text_change(field: &str) -> PartnerFieldChange {
    change(field, Value::Null, Value::Null)
}

pub(crate) fn payload(
    campaign: &CampaignRow,
    p: &PartnerRow,
    what: PartnerChange,
) -> PartnerUpdatedV1 {
    PartnerUpdatedV1 {
        campaign: campaign.key(),
        partner_id: p.id,
        change: what,
        from_stage: None,
        to_stage: None,
        fields: Vec::new(),
        deliverable_id: None,
        feedback_id: None,
        route: None,
    }
}

pub(crate) fn history(
    cx: &Ctx,
    kind: PartnerEventKind,
    from: Option<PartnerStage>,
    to: Option<PartnerStage>,
    detail: &str,
) -> EventRow {
    EventRow {
        id: Uuid::now_v7(),
        at: cx.now(),
        actor_id: cx.actor().user_id().as_uuid(),
        by_agent: is_agent(cx),
        kind: kind.as_str().to_owned(),
        from_stage: from.map(|s| s.as_str().to_owned()),
        to_stage: to.map(|s| s.as_str().to_owned()),
        detail: detail.to_owned(),
    }
}

/// Sets the audit columns and the next version of a changed partner.
pub(crate) fn touched(cx: &Ctx, p: &mut PartnerRow) -> Result<(), CampaignsError> {
    p.version = next_version(p.version)?;
    p.updated_at = cx.now();
    p.updated_by = cx.actor().user_id().as_uuid();
    Ok(())
}

fn money_of(minor: Option<i64>, currency: &Option<String>) -> Option<Money> {
    match (minor, currency) {
        (Some(amount_minor), Some(currency)) => Some(Money {
            amount_minor,
            currency: currency.clone(),
        }),
        _ => None,
    }
}

/// The fee and the value given summed per currency; nothing is converted.
pub(crate) fn cost_of(p: &PartnerRow) -> Vec<Money> {
    let mut sums: BTreeMap<String, i64> = BTreeMap::new();
    for m in [
        money_of(p.fee_minor, &p.fee_currency),
        money_of(p.value_given_minor, &p.value_given_currency),
    ]
    .into_iter()
    .flatten()
    {
        let s = sums.entry(m.currency).or_default();
        *s = s.saturating_add(m.amount_minor);
    }
    sums.into_iter()
        .map(|(currency, amount_minor)| Money {
            amount_minor,
            currency,
        })
        .collect()
}

/// A reach checked: a source is required.
fn clean_reach(r: &Reach) -> Result<Reach, CampaignsError> {
    if r.audience < 0 {
        return Err(invalid("/reach/audience", "The audience is not negative."));
    }
    let source = trimmed(&r.source, 500, "/reach/source")?;
    if source.is_empty() {
        return Err(invalid(
            "/reach/source",
            "Say where the audience number comes from.",
        ));
    }
    Ok(Reach {
        audience: r.audience,
        source,
        as_of: r.as_of,
    })
}

/// An access checked, with `expires_at` derived from the length when only the length is sent.
pub(crate) fn prep_access(input: &AccessInput) -> Result<Access, CampaignsError> {
    if let Some(days) = input.length_days
        && !(1..=3650).contains(&days)
    {
        return Err(invalid("/length_days", "The length is 1 to 3650 days."));
    }
    let expires_at = match (input.expires_at, input.length_days) {
        (Some(d), _) => Some(d),
        (None, Some(days)) => Some(
            plus_days(input.granted_at, days)
                .ok_or_else(|| invalid("/length_days", "The end date is out of range."))?,
        ),
        (None, None) => None,
    };
    if let Some(e) = expires_at
        && e < input.granted_at
    {
        return Err(invalid(
            "/expires_at",
            "The access cannot end before it was granted.",
        ));
    }
    Ok(Access {
        kind: input.kind,
        length_days: input.length_days,
        workspace: trimmed(
            input.workspace.as_deref().unwrap_or_default(),
            200,
            "/workspace",
        )?,
        note: trimmed(input.note.as_deref().unwrap_or_default(), 2000, "/note")?,
        granted_at: input.granted_at,
        expires_at,
    })
}

/// A patch checked before any row is touched.
#[derive(Clone)]
struct PreparedPatch {
    patch: PartnerPatch,
    outlet: Option<String>,
    outlet_url: Option<Option<String>>,
    notes: Option<String>,
    reach: Option<Option<Reach>>,
    fee: Option<Option<(i64, String)>>,
    value_given: Option<Option<(i64, String)>>,
}

fn prep_patch(patch: PartnerPatch) -> Result<PreparedPatch, CampaignsError> {
    let outlet = patch
        .outlet
        .as_deref()
        .map(|o| trimmed(o, MAX_OUTLET, "/outlet"))
        .transpose()?;
    let outlet_url = match &patch.outlet_url {
        Some(Some(u)) => Some(Some(http_url(u, "/outlet_url")?)),
        Some(None) => Some(None),
        None => None,
    };
    let notes = patch
        .notes
        .as_deref()
        .map(|n| trimmed(n, MAX_NOTES, "/notes"))
        .transpose()?;
    let reach = match &patch.reach {
        Some(Some(r)) => Some(Some(clean_reach(r)?)),
        Some(None) => Some(None),
        None => None,
    };
    let amount = |m: &Option<Option<Money>>, pointer: &str| match m {
        Some(Some(m)) => money(m, pointer).map(|v| Some(Some(v))),
        Some(None) => Ok(Some(None)),
        None => Ok(None),
    };
    let fee = amount(&patch.fee, "/fee")?;
    let value_given = amount(&patch.value_given, "/value_given")?;
    if let Some(list) = &patch.deliverables {
        if list.len() > MAX_DELIVERABLES {
            return Err(invalid("/deliverables", "At most 20 deliverables."));
        }
        for (i, d) in list.iter().enumerate() {
            let title = d.title.trim();
            if title.is_empty() || title.chars().count() > 200 {
                return Err(invalid(
                    &format!("/deliverables/{i}/title"),
                    "The title is 1 to 200 characters.",
                ));
            }
            if let Some(u) = &d.url {
                http_url(u, &format!("/deliverables/{i}/url"))?;
            }
        }
    }
    Ok(PreparedPatch {
        patch,
        outlet,
        outlet_url,
        notes,
        reach,
        fee,
        value_given,
    })
}

/// What recording an access for a reviewed proposal asks for (amendment A2).
#[derive(Debug, Clone)]
pub struct ApplyRecordAccess {
    /// The campaign key, `MC-n`.
    pub campaign: String,
    /// The partner.
    pub partner_id: Uuid,
    /// The partner version the proposal was made against.
    pub expected_version: Version,
    /// The access to record.
    pub access: AccessInput,
    /// The proposal; with the operation it keys the apply ledger.
    pub proposal_id: Uuid,
    /// The proposal key, `PC-n`, for the audit row.
    pub proposal_key: Option<String>,
}

/// What a recorded access did, as stored in the apply ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecordedAccess {
    /// The partner.
    pub partner_id: Uuid,
    /// Its version after the change.
    pub version: Version,
    /// Its stage after the change.
    pub stage: PartnerStage,
    /// The access it replaced, if it had one.
    #[serde(default)]
    pub previous: Option<Access>,
}

/// The result of [`apply_record_access`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// The access was recorded now, or an earlier call with the same proposal recorded it and this
    /// is its stored result.
    Applied(RecordedAccess),
    /// The partner changed since the proposal was made; nothing was written.
    Stale {
        /// The partner's current version.
        current: Version,
    },
}

/// A failure inside the caller's transaction; the caller rolls back and may retry it.
#[derive(Debug)]
pub struct ApplyFailure(Failure);

impl Transient for ApplyFailure {
    fn transient_sqlstate(&self) -> Option<&str> {
        self.0.transient_sqlstate()
    }
}

impl From<ApplyFailure> for CampaignsError {
    fn from(e: ApplyFailure) -> Self {
        e.0.into()
    }
}

/// Records an access for an approved proposal in the caller's transaction (amendment A2): the
/// reviewer's context is authorized (write on the campaign, campaign open), the partner version
/// is compared, and the change, its history, the audit row and the apply-ledger result are
/// written together. A replay with the same proposal returns the stored result.
///
/// # Errors
/// As [`PartnersService::record_access`], without `VersionConflict` (that is `Stale`).
pub async fn apply_record_access(
    deps: &CampaignsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    input: ApplyRecordAccess,
) -> Result<ApplyOutcome, ApplyFailure> {
    Service::new(deps.clone())
        .apply_record_access_in(tx, cx, input)
        .await
        .map_err(ApplyFailure)
}

/// A new deliverable list with one history row and event for each deliverable that changed.
type Merged = (Vec<Deliverable>, Vec<(EventRow, PartnerUpdatedV1)>);

/// Everything a read of partners needs from the database.
struct Loaded {
    campaign: CampaignRow,
    rows: Vec<PartnerRow>,
    links: HashMap<String, repo::LinkRow>,
    leads: BTreeMap<String, i64>,
    feedback: BTreeMap<Uuid, i64>,
}

impl Service {
    /// The campaign as a reader sees it.
    async fn readable(&self, tx: &mut Tx, cx: &Ctx, key: &str) -> Result<CampaignRow, Failure> {
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let row = repo::read_campaign(tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        Ok(row)
    }

    /// Whether the caller could write partners now, before any side effect outside the
    /// transaction (a person made in the CRM, for one).
    /// Checks the caller may edit the campaign; answers its project (ADR-0112).
    async fn preflight(&self, cx: &Ctx, key: &str) -> Result<Uuid, Failure> {
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Write, &row.guard())?;
        self.project_writable(cx, row.guard().project).await?;
        let team = repo::team(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        if !role_of(cx, &row, &team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        require_open(&row)?;
        Ok(repo::project_of(row.project_id))
    }

    async fn load(
        &self,
        tx: &mut Tx,
        campaign: CampaignRow,
        rows: Vec<PartnerRow>,
    ) -> Result<Loaded, Failure> {
        let links = repo::links(tx, campaign.id)
            .await?
            .into_iter()
            .map(|l| (l.code.clone(), l))
            .collect();
        let leads = prepo::leads_by_code(tx, campaign.id).await?;
        let feedback = prepo::feedback_counts(tx, campaign.id).await?;
        Ok(Loaded {
            campaign,
            rows,
            links,
            leads,
            feedback,
        })
    }

    /// The DTOs of loaded rows: names from the people directory, traffic from its port.
    /// The name shown for a person the directory did not name: the stored key while the CRM is
    /// not enabled (names are unavailable, not unknown), the placeholder otherwise.
    fn unknown_person(&self, key: &str) -> String {
        if self.deps.keys.crm_enabled() {
            UNKNOWN_PERSON.to_owned()
        } else {
            key.to_owned()
        }
    }

    async fn build(&self, cx: &Ctx, l: Loaded) -> Result<Vec<Partner>, CampaignsError> {
        let person_keys: Vec<String> = l.rows.iter().filter_map(|p| p.person_key.clone()).collect();
        let company_keys: Vec<String> = l
            .rows
            .iter()
            .filter_map(|p| p.company_key.clone())
            .collect();
        let codes: Vec<String> = l.rows.iter().filter_map(|p| p.link_code.clone()).collect();
        // A marker whose proposal is decided no longer shows (CM5b decision D4).
        let markers: Vec<String> = l
            .rows
            .iter()
            .filter_map(|p| p.access_proposal_key.clone())
            .collect();
        let decided = if markers.is_empty() {
            std::collections::BTreeSet::new()
        } else {
            self.decided_proposals(&markers).await
        };
        let names = if person_keys.is_empty() {
            BTreeMap::new()
        } else {
            self.deps
                .people
                .person_names(cx, &person_keys)
                .await
                .map_err(unavailable)?
        };
        let companies = if company_keys.is_empty() {
            BTreeMap::new()
        } else {
            self.deps
                .people
                .company_names(cx, &company_keys)
                .await
                .map_err(unavailable)?
        };
        let traffic = if codes.is_empty() {
            BTreeMap::new()
        } else {
            // Traffic is a courtesy: a failing source shows "no data", not an error.
            self.deps
                .traffic
                .for_codes(cx, &l.campaign.slug, &codes)
                .await
                .unwrap_or_default()
        };
        let campaign_key = l.campaign.key();
        l.rows
            .iter()
            .map(|p| {
                let link = p.link_code.as_ref().and_then(|c| l.links.get(c));
                Ok(Partner {
                    id: p.id,
                    version: p.version,
                    campaign_key: campaign_key.clone(),
                    person: match &p.person_key {
                        Some(k) => PartnerPersonRef {
                            key: Some(k.clone()),
                            name: names
                                .get(k)
                                .cloned()
                                .unwrap_or_else(|| self.unknown_person(k)),
                        },
                        None => PartnerPersonRef {
                            key: None,
                            name: ERASED.to_owned(),
                        },
                    },
                    company: p.company_key.as_ref().map(|k| PartnerCompanyRef {
                        key: k.clone(),
                        name: companies
                            .get(k)
                            .cloned()
                            .unwrap_or_else(|| "Unknown company".to_owned()),
                    }),
                    outlet: p.outlet.clone(),
                    outlet_url: p.outlet_url.clone(),
                    stage: stage_of(p)?,
                    stage_since: p.stage_since,
                    access: p.access.as_ref().map(stored).transpose()?,
                    deliverables: stored(&p.deliverables)?,
                    reach: p.reach.as_ref().map(stored).transpose()?,
                    fee: money_of(p.fee_minor, &p.fee_currency),
                    value_given: money_of(p.value_given_minor, &p.value_given_currency),
                    cost: cost_of(p),
                    link: link
                        .map(|l| {
                            super::links::link_view(l).map(|v| PartnerLink {
                                code: v.code,
                                url: v.url,
                            })
                        })
                        .transpose()?,
                    traffic: p.link_code.as_ref().map(|c| {
                        let t = traffic.get(c);
                        PartnerTraffic {
                            visits: t.map(|t| t.visits),
                            signups: None,
                            data_through: t.map(|t| t.data_through),
                        }
                    }),
                    leads: p
                        .link_code
                        .as_ref()
                        .and_then(|c| l.leads.get(c))
                        .copied()
                        .unwrap_or(0),
                    access_proposal: p
                        .access_proposal_key
                        .as_ref()
                        .filter(|k| !decided.contains(*k))
                        .map(|k| AccessProposal {
                            proposal_key: k.clone(),
                            review_url: format!("/review/{k}"),
                        }),
                    notes: p.notes.clone(),
                    feedback_count: l.feedback.get(&p.id).copied().unwrap_or(0),
                    created_at: p.created_at,
                    updated_at: p.updated_at,
                })
            })
            .collect()
    }

    /// One partner as a reader sees it.
    async fn view_one(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<Partner, CampaignsError> {
        let (loaded, ()) = self.load_one(cx, key, id).await?;
        self.build(cx, loaded)
            .await?
            .pop()
            .ok_or(CampaignsError::NotFound)
    }

    async fn load_one(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<(Loaded, ()), Failure> {
        let mut tx = self.begin_read(cx).await?;
        let campaign = self.readable(&mut tx, cx, key).await?;
        let p = prepo::partner(&mut tx, campaign.id, id, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        let loaded = self.load(&mut tx, campaign, vec![p]).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok((loaded, ()))
    }

    /// Adds or removes the `partner_of` link of a person; a person the graph does not know yet
    /// is skipped (the link is a derived index, the partner row is the record).
    async fn graph_partner_link(
        &self,
        tx: &mut Tx,
        campaign: &CampaignRow,
        person_key: &str,
        add: bool,
    ) -> Result<(), Failure> {
        let Some(person) = prepo::person_entity(&self.deps.graph, tx, person_key).await? else {
            return Ok(());
        };
        let outcome = if add {
            self.deps
                .graph
                .link(
                    tx,
                    GraphAccess::System,
                    NewLink {
                        from: person,
                        to: campaign.id,
                        kind: "partner_of".to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await
        } else {
            self.deps
                .graph
                .unlink(
                    tx,
                    GraphAccess::System,
                    LinkKey {
                        from: person,
                        to: campaign.id,
                        kind: "partner_of".to_owned(),
                        source: LinkSource::System,
                        anchor: None,
                    },
                )
                .await
        };
        match outcome {
            Ok(_) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    pub(crate) async fn emit_partner(
        &self,
        tx: &mut Tx,
        campaign: &CampaignRow,
        p: &PartnerUpdatedV1,
    ) -> Result<(), Failure> {
        self.emit(
            tx,
            "campaigns.partner.updated",
            campaign,
            p,
            facets(&campaign.status, &campaign.kind),
        )
        .await
    }

    /// Reads and locks a partner of a locked campaign.
    pub(crate) async fn locked_partner(
        &self,
        tx: &mut Tx,
        campaign: &CampaignRow,
        id: Uuid,
    ) -> Result<PartnerRow, Failure> {
        Ok(prepo::partner(tx, campaign.id, id, true)
            .await?
            .ok_or(CampaignsError::NotFound)?)
    }

    // -------------------------------------------------------------------------------- reads

    async fn partner_list_in(
        &self,
        cx: &Ctx,
        key: &str,
        query: PartnerQuery,
    ) -> Result<PartnerPage, Failure> {
        self.enabled(cx)?;
        let limit = query.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
        let mut tx = self.begin_read(cx).await?;
        let campaign = self.readable(&mut tx, cx, key).await?;
        let mut rows = prepo::partners(
            &mut tx,
            campaign.id,
            query.stage.map(PartnerStage::as_str),
            query.after,
            i64::from(limit) + 1,
        )
        .await?;
        let next = if rows.len() > limit as usize {
            rows.truncate(limit as usize);
            rows.last().map(|p| p.id)
        } else {
            None
        };
        let loaded = self.load(&mut tx, campaign, rows).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(PartnerPage {
            items: self.build(cx, loaded).await?,
            next,
        })
    }

    async fn partner_campaign_in(&self, cx: &Ctx, id: Uuid) -> Result<PartnerCampaign, Failure> {
        self.enabled(cx)?;
        let mut tx = self.begin_read(cx).await?;
        let campaign: Option<Uuid> =
            sqlx::query_scalar("SELECT campaign_id FROM campaigns.partner WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?;
        let campaign = campaign.ok_or(CampaignsError::NotFound)?;
        let row =
            repo::read_campaign(&mut tx, cx.principal(), repo::Which::Id(campaign), false).await?;
        tx.rollback().await.map_err(Failure::from)?;
        Ok(PartnerCampaign {
            id: row.id,
            key: row.key(),
        })
    }

    async fn detail_in(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<PartnerDetail, Failure> {
        self.enabled(cx)?;
        let mut tx = self.begin_read(cx).await?;
        let campaign = self.readable(&mut tx, cx, key).await?;
        let p = prepo::partner(&mut tx, campaign.id, id, false)
            .await?
            .ok_or(CampaignsError::NotFound)?;
        let events = prepo::events(&mut tx, p.id).await?;
        let feedback = prepo::feedback(&mut tx, p.id).await?;
        // The count stays for everyone; who the leads are needs `dc:crm.pii` (ADR-0104).
        let lead_keys = match &p.link_code {
            Some(code) if may_identify(cx) => {
                prepo::lead_persons(&mut tx, campaign.id, code, MAX_LEAD_PERSONS).await?
            }
            _ => Vec::new(),
        };
        let loaded = self.load(&mut tx, campaign, vec![p]).await?;
        tx.rollback().await.map_err(Failure::from)?;
        let mut users: Vec<Uuid> = events.iter().map(|e| e.actor_id).collect();
        users.extend(feedback.iter().map(|f| f.created_by));
        let users = self.user_refs(users).await?;
        let user = |id: &Uuid| -> Result<UserRef, CampaignsError> {
            users.get(id).cloned().ok_or_else(|| unavailable("user"))
        };
        let lead_names = if lead_keys.is_empty() {
            BTreeMap::new()
        } else {
            self.deps
                .people
                .person_names(cx, &lead_keys)
                .await
                .map_err(unavailable)?
        };
        let partner = self
            .build(cx, loaded)
            .await?
            .pop()
            .ok_or(CampaignsError::NotFound)?;
        Ok(PartnerDetail {
            partner,
            events: events
                .iter()
                .map(|e| {
                    Ok(PartnerEvent {
                        id: e.id,
                        at: e.at,
                        actor: user(&e.actor_id)?,
                        by_agent: e.by_agent,
                        kind: PartnerEventKind::parse(&e.kind)
                            .ok_or_else(|| unavailable("event kind"))?,
                        from_stage: e.from_stage.as_deref().and_then(PartnerStage::parse),
                        to_stage: e.to_stage.as_deref().and_then(PartnerStage::parse),
                        detail: e.detail.clone(),
                    })
                })
                .collect::<Result<_, CampaignsError>>()?,
            feedback: feedback
                .iter()
                .map(|f| {
                    Ok(PartnerFeedback {
                        id: f.id,
                        partner_id: f.partner_id,
                        quote: f.quote.clone(),
                        source: f.source.clone(),
                        task_key: f.task_key.clone(),
                        product_feedback: f.product_feedback,
                        product_note_key: f.product_note_key.clone(),
                        created_by: user(&f.created_by)?,
                        created_at: f.created_at,
                    })
                })
                .collect::<Result<_, CampaignsError>>()?,
            lead_persons: lead_keys
                .iter()
                .map(|k| PartnerPersonRef {
                    key: Some(k.clone()),
                    name: lead_names
                        .get(k)
                        .cloned()
                        .unwrap_or_else(|| self.unknown_person(k)),
                })
                .collect(),
        })
    }

    // ------------------------------------------------------------------------------ mutations

    async fn partner_create_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewPartner,
    ) -> Result<Uuid, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let outlet = trimmed(&input.outlet, MAX_OUTLET, "/outlet")?;
        let outlet_url = input
            .outlet_url
            .as_deref()
            .map(|u| http_url(u, "/outlet_url"))
            .transpose()?;
        let notes = trimmed(
            input.notes.as_deref().unwrap_or_default(),
            MAX_NOTES,
            "/notes",
        )?;
        let stage = input.stage.unwrap_or(PartnerStage::Researching);
        if stage == PartnerStage::AccessGranted {
            return Err(CampaignsError::PartnerStageNeedsAccess.into());
        }
        // The CRM is not enabled: a new person with an address is still created, through the
        // Directory (release R2); every other way to add a partner needs the CRM.
        let without_crm = input.person_key.is_none()
            && input.company_key.is_none()
            && input.new_person.as_ref().is_some_and(|n| n.email.is_some())
            && self.deps.people.creates_without_crm(cx).await;
        if !without_crm {
            super::crm_gate(self.deps.keys.as_ref())?;
        }
        match (&input.person_key, &input.new_person) {
            (Some(_), None) | (None, Some(_)) => {}
            _ => {
                return Err(invalid("/person_key", "Send either person_key or new_person.").into());
            }
        }
        if let Some(c) = &input.company_key
            && !self
                .deps
                .keys
                .company_exists(cx, c)
                .await
                .map_err(unavailable)?
        {
            return Err(invalid("/company_key", "The company does not exist.").into());
        }
        let project = self.preflight(cx, key).await?;
        let person_key = match (&input.person_key, &input.new_person) {
            (Some(k), _) => {
                let found = self
                    .deps
                    .people
                    .person(cx, k)
                    .await
                    .map_err(unavailable)?
                    .ok_or(CampaignsError::UnknownPerson)?;
                // An erased person is never attached again (ADR-0019).
                if found.erased {
                    return Err(CampaignsError::UnknownPerson.into());
                }
                found.key
            }
            (None, Some(n)) => {
                let name = n.full_name.trim();
                if name.is_empty() || name.chars().count() > 200 {
                    return Err(invalid(
                        "/new_person/full_name",
                        "The name is 1 to 200 characters.",
                    )
                    .into());
                }
                // The CRM write runs inside a fence hold: a purge waits for it to end.
                let hold = self.hold(cx).await?;
                let ensured = self
                    .deps
                    .people
                    .ensure_person(
                        cx,
                        EnsurePartnerPerson {
                            full_name: name.to_owned(),
                            email: n.email.clone(),
                            linkedin_url: n.linkedin_url.clone(),
                            // A tool call derives the key from its own, so a retry finds the
                            // person it made (amendment A5).
                            request_key: super::request::Request::current()
                                .map(|r| r.item_key(0))
                                .or_else(|| input.request_key.clone())
                                .map(|k| format!("campaigns.new_partner:{k}")),
                            project: Some(project),
                        },
                    )
                    .await
                    .map_err(|e| match e {
                        PeopleError::Invalid => {
                            invalid("/new_person/email", "The CRM does not accept this person.")
                        }
                        PeopleError::Forbidden => CampaignsError::Forbidden,
                        PeopleError::Unavailable => unavailable("people"),
                    })?;
                hold.release().await?;
                if ensured.erased {
                    return Err(
                        invalid("/new_person", "The CRM does not accept this person.").into(),
                    );
                }
                ensured.key
            }
            (None, None) => unreachable!("checked above"),
        };
        let id = Uuid::now_v7();
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        let company_key = input.company_key.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, person_key) =
                (s.clone(), caller.clone(), key.clone(), person_key.clone());
            let (outlet, outlet_url, notes, company_key) = (
                outlet.clone(),
                outlet_url.clone(),
                notes.clone(),
                company_key.clone(),
            );
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                if prepo::partner_of_person(tx, campaign.id, &person_key).await? {
                    return Err(CampaignsError::PartnerExists.into());
                }
                let me = cx.actor().user_id().as_uuid();
                let p = PartnerRow {
                    id,
                    campaign_id: campaign.id,
                    person_key: Some(person_key.clone()),
                    company_key,
                    outlet,
                    outlet_url,
                    stage: stage.as_str().to_owned(),
                    stage_since: date_of(cx.now()),
                    access: None,
                    deliverables: json!([]),
                    reach: None,
                    fee_minor: None,
                    fee_currency: None,
                    value_given_minor: None,
                    value_given_currency: None,
                    link_code: None,
                    access_proposal_key: None,
                    reminder_task_key: None,
                    reminder_notified_at: None,
                    notes,
                    version: Version::INITIAL,
                    created_at: cx.now(),
                    created_by: me,
                    updated_at: cx.now(),
                    updated_by: me,
                };
                prepo::insert_partner(tx, &p).await?;
                prepo::insert_event(
                    tx,
                    p.id,
                    &history(&cx, PartnerEventKind::Created, None, Some(stage), "Added"),
                )
                .await?;
                s.graph_partner_link(tx, &campaign, &person_key, true)
                    .await?;
                let mut e = payload(&campaign, &p, PartnerChange::Created);
                e.to_stage = Some(stage);
                s.emit_partner(tx, &campaign, &e).await?;
                s.record_effect(tx, &cx, || {
                    crate::agent::partner_value(&campaign.key(), id, stage, p.version)
                })
                .await?;
                Ok(id)
            })
        })
        .await
    }

    async fn partner_update_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        patch: PartnerPatch,
        expected: Option<Version>,
    ) -> Result<Uuid, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
        }
        let prepared = prep_patch(patch)?;
        if let Some(Some(_)) = &prepared.patch.company_key {
            super::crm_gate(self.deps.keys.as_ref())?;
        }
        if let Some(Some(c)) = &prepared.patch.company_key
            && !self
                .deps
                .keys
                .company_exists(cx, c)
                .await
                .map_err(unavailable)?
        {
            return Err(invalid("/company_key", "The company does not exist.").into());
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, prep) = (s.clone(), caller.clone(), key.clone(), prepared.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let mut p = s.locked_partner(tx, &campaign, id).await?;
                check_version(expected, p.version)?;
                s.patch_on(tx, &cx, &campaign, &mut p, &prep).await?;
                let stage = stage_of(&p)?;
                s.record_effect(tx, &cx, || {
                    crate::agent::partner_value(&campaign.key(), id, stage, p.version)
                })
                .await?;
                Ok(id)
            })
        })
        .await
    }

    /// Applies a prepared patch to a locked partner, writing the history and the events.
    async fn patch_on(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        campaign: &CampaignRow,
        p: &mut PartnerRow,
        prep: &PreparedPatch,
    ) -> Result<(), Failure> {
        // A fee or a value given is an amount a currency change must see (PJ6 M6).
        if prep.fee.is_some() || prep.value_given.is_some() {
            crate::lead_repo::lock_money_shared(tx, campaign.guard().project).await?;
        }
        let today = date_of(cx.now());
        let mut fields: Vec<PartnerFieldChange> = Vec::new();
        let mut events: Vec<(EventRow, PartnerUpdatedV1)> = Vec::new();
        if let Some(c) = &prep.patch.company_key
            && *c != p.company_key
        {
            p.company_key.clone_from(c);
            fields.push(text_change("company"));
        }
        if let Some(o) = &prep.outlet
            && *o != p.outlet
        {
            p.outlet.clone_from(o);
            fields.push(text_change("outlet"));
        }
        if let Some(u) = &prep.outlet_url
            && *u != p.outlet_url
        {
            p.outlet_url.clone_from(u);
            fields.push(text_change("outlet_url"));
        }
        if let Some(n) = &prep.notes
            && *n != p.notes
        {
            p.notes.clone_from(n);
            fields.push(text_change("notes"));
        }
        if let Some(f) = &prep.fee {
            let new = f.clone();
            if new != p.fee_minor.zip(p.fee_currency.clone()) {
                (p.fee_minor, p.fee_currency) =
                    new.map_or((None, None), |(m, c)| (Some(m), Some(c)));
                fields.push(text_change("fee"));
            }
        }
        if let Some(f) = &prep.value_given {
            let new = f.clone();
            if new != p.value_given_minor.zip(p.value_given_currency.clone()) {
                (p.value_given_minor, p.value_given_currency) =
                    new.map_or((None, None), |(m, c)| (Some(m), Some(c)));
                fields.push(text_change("value_given"));
            }
        }
        if !fields.is_empty() {
            let mut e = payload(campaign, p, PartnerChange::Updated);
            e.fields = fields;
            events.push((
                history(cx, PartnerEventKind::Updated, None, None, "Edited"),
                e,
            ));
        }
        if let Some(r) = &prep.reach {
            let old: Option<Reach> = p.reach.as_ref().map(stored).transpose()?;
            if *r != old {
                p.reach = r
                    .as_ref()
                    .map(serde_json::to_value)
                    .transpose()
                    .map_err(unavailable)?;
                let mut e = payload(campaign, p, PartnerChange::Reach);
                e.fields = vec![change(
                    "as_of",
                    old.map_or(Value::Null, |o| json!(o.as_of)),
                    r.as_ref().map_or(Value::Null, |n| json!(n.as_of)),
                )];
                events.push((
                    history(cx, PartnerEventKind::Reach, None, None, "Reach updated"),
                    e,
                ));
            }
        }
        if let Some(inputs) = &prep.patch.deliverables {
            let old: Vec<Deliverable> = stored(&p.deliverables)?;
            let (list, mut changes) =
                self.merge_deliverables(cx, campaign, p, &old, inputs, today)?;
            if list != old {
                p.deliverables = serde_json::to_value(&list).map_err(unavailable)?;
                events.append(&mut changes);
            }
        }
        if events.is_empty() {
            return Ok(());
        }
        touched(cx, p)?;
        prepo::save_partner(tx, p).await?;
        for (h, e) in &events {
            prepo::insert_event(tx, p.id, h).await?;
            self.emit_partner(tx, campaign, e).await?;
        }
        Ok(())
    }

    /// The new deliverable list and one history row and event for each deliverable that changed.
    fn merge_deliverables(
        &self,
        cx: &Ctx,
        campaign: &CampaignRow,
        p: &PartnerRow,
        old: &[Deliverable],
        inputs: &[DeliverableInput],
        today: Date,
    ) -> Result<Merged, CampaignsError> {
        let mut out: Vec<Deliverable> = Vec::new();
        let mut events = Vec::new();
        for (i, d) in inputs.iter().enumerate() {
            let before = match d.id {
                Some(id) => Some(old.iter().find(|o| o.id == id).ok_or_else(|| {
                    invalid(&format!("/deliverables/{i}/id"), "No such deliverable.")
                })?),
                None => None,
            };
            let status = d
                .status
                .or_else(|| before.map(|b| b.status))
                .unwrap_or(DeliverableStatus::Planned);
            let published_on = d.published_on.or_else(|| {
                (status == DeliverableStatus::Published)
                    .then(|| before.and_then(|b| b.published_on).unwrap_or(today))
            });
            let now = Deliverable {
                id: d.id.unwrap_or_else(Uuid::now_v7),
                kind: d.kind,
                title: d.title.trim().to_owned(),
                due: d.due,
                url: d.url.as_deref().map(str::trim).map(str::to_owned),
                published_on,
                status,
            };
            if out.iter().any(|o| o.id == now.id) {
                return Err(invalid(
                    &format!("/deliverables/{i}/id"),
                    "A duplicate deliverable.",
                ));
            }
            let (what, label) = match before {
                None => (Some(PartnerChange::DeliverableAdded), "Added"),
                Some(b) if *b == now => (None, ""),
                Some(b)
                    if b.status != DeliverableStatus::Published
                        && now.status == DeliverableStatus::Published =>
                {
                    (Some(PartnerChange::DeliverablePublished), "Published")
                }
                Some(_) => (Some(PartnerChange::DeliverableUpdated), "Updated"),
            };
            if let Some(what) = what {
                let mut e = payload(campaign, p, what);
                e.deliverable_id = Some(now.id);
                e.fields = vec![
                    change("kind", Value::Null, json!(now.kind)),
                    change(
                        "status",
                        before.map_or(Value::Null, |b| json!(b.status)),
                        json!(now.status),
                    ),
                ];
                events.push((
                    history(
                        cx,
                        PartnerEventKind::Deliverable,
                        None,
                        None,
                        &format!("{label}: {}", now.title),
                    ),
                    e,
                ));
            }
            out.push(now);
        }
        for gone in old.iter().filter(|o| !out.iter().any(|n| n.id == o.id)) {
            let mut e = payload(campaign, p, PartnerChange::DeliverableUpdated);
            e.deliverable_id = Some(gone.id);
            e.fields = vec![change("removed", json!(false), json!(true))];
            events.push((
                history(
                    cx,
                    PartnerEventKind::Deliverable,
                    None,
                    None,
                    &format!("Removed: {}", gone.title),
                ),
                e,
            ));
        }
        Ok((out, events))
    }

    async fn move_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: MoveStage,
        expected: Option<Version>,
    ) -> Result<Uuid, Failure> {
        self.change_in(cx, key, id, None, Some(input), expected)
            .await
    }

    /// A field patch, a stage move or both on one partner, in ONE transaction that also stores
    /// the call's answer: a failure between the two leaves neither (CM5b review, finding 1).
    pub(crate) async fn change_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        patch: Option<PartnerPatch>,
        input: Option<MoveStage>,
        expected: Option<Version>,
    ) -> Result<Uuid, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            if input
                .as_ref()
                .is_some_and(|m| m.stage == PartnerStage::AccessGranted)
            {
                return Err(CampaignsError::AgentUnsupported.into());
            }
            agent_direct(cx)?;
            if expected.is_none() {
                return Err(CampaignsError::PreconditionRequired.into());
            }
        }
        let prepared = patch.map(prep_patch).transpose()?;
        if let Some(Some(Some(_))) = prepared.as_ref().map(|p| p.patch.company_key.as_ref()) {
            super::crm_gate(self.deps.keys.as_ref())?;
        }
        if let Some(Some(Some(c))) = prepared.as_ref().map(|p| p.patch.company_key.as_ref())
            && !self
                .deps
                .keys
                .company_exists(cx, c)
                .await
                .map_err(unavailable)?
        {
            return Err(invalid("/company_key", "The company does not exist.").into());
        }
        let moved = match input {
            Some(m) => {
                let note = trimmed(m.note.as_deref().unwrap_or_default(), MAX_NOTE, "/note")?;
                Some((m.stage, note))
            }
            None => None,
        };
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            let (prep, moved) = (prepared.clone(), moved.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let mut p = s.locked_partner(tx, &campaign, id).await?;
                check_version(expected, p.version)?;
                if let Some(prep) = &prep {
                    s.patch_on(tx, &cx, &campaign, &mut p, prep).await?;
                    super::partner_access::failpoint(
                        super::partner_access::FailAt::BetweenPatchAndMove,
                    )?;
                }
                if let Some((to, note)) = &moved {
                    s.move_on(tx, &cx, &campaign, &mut p, *to, note).await?;
                }
                let stage = stage_of(&p)?;
                s.record_effect(tx, &cx, || {
                    crate::agent::partner_value(&campaign.key(), id, stage, p.version)
                })
                .await?;
                Ok(id)
            })
        })
        .await
    }

    /// Moves a locked partner to `to`: the history, the event and the stage date.
    async fn move_on(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        campaign: &CampaignRow,
        p: &mut PartnerRow,
        to: PartnerStage,
        note: &str,
    ) -> Result<(), Failure> {
        let from = stage_of(p)?;
        if from == to {
            return Ok(());
        }
        if to == PartnerStage::AccessGranted && p.access.is_none() {
            return Err(CampaignsError::PartnerStageNeedsAccess.into());
        }
        p.stage = to.as_str().to_owned();
        p.stage_since = date_of(cx.now());
        touched(cx, p)?;
        prepo::save_partner(tx, p).await?;
        prepo::insert_event(
            tx,
            p.id,
            &history(cx, PartnerEventKind::Stage, Some(from), Some(to), note),
        )
        .await?;
        let mut e = payload(campaign, p, PartnerChange::Stage);
        e.from_stage = Some(from);
        e.to_stage = Some(to);
        self.emit_partner(tx, campaign, &e).await?;
        Ok(())
    }

    /// Sets the access of a locked partner, moves it to `access_granted` when it is earlier,
    /// re-arms the expiry reminder and writes the history and the event.
    async fn record_access_on(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        campaign: &CampaignRow,
        p: &mut PartnerRow,
        access: &Access,
    ) -> Result<(), Failure> {
        let previous: Option<Access> = p.access.as_ref().map(stored).transpose()?;
        let from = stage_of(p)?;
        let moved = from.rank() < PartnerStage::AccessGranted.rank();
        if moved {
            p.stage = PartnerStage::AccessGranted.as_str().to_owned();
            p.stage_since = date_of(cx.now());
        }
        p.access = Some(serde_json::to_value(access).map_err(unavailable)?);
        p.reminder_task_key = None;
        p.reminder_notified_at = None;
        touched(cx, p)?;
        prepo::save_partner(tx, p).await?;
        let mut detail = format!("Recorded {} access", access.kind.as_str().replace('_', " "));
        if let Some(prev) = &previous {
            detail.push_str(&format!(
                " (replaces {} access granted {})",
                prev.kind.as_str().replace('_', " "),
                prev.granted_at
            ));
        }
        let to = moved.then_some(PartnerStage::AccessGranted);
        prepo::insert_event(
            tx,
            p.id,
            &history(
                cx,
                PartnerEventKind::Access,
                moved.then_some(from),
                to,
                &detail,
            ),
        )
        .await?;
        let mut e = payload(campaign, p, PartnerChange::Access);
        e.from_stage = moved.then_some(from);
        e.to_stage = to;
        e.fields = vec![
            change(
                "kind",
                previous.as_ref().map_or(Value::Null, |a| json!(a.kind)),
                json!(access.kind),
            ),
            change(
                "granted_at",
                previous
                    .as_ref()
                    .map_or(Value::Null, |a| json!(a.granted_at)),
                json!(access.granted_at),
            ),
            change(
                "expires_at",
                previous
                    .as_ref()
                    .map_or(Value::Null, |a| json!(a.expires_at)),
                json!(access.expires_at),
            ),
        ];
        self.emit_partner(tx, campaign, &e).await
    }

    async fn record_access_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: AccessInput,
        expected: Option<Version>,
    ) -> Result<Uuid, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let access = prep_access(&input)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, access) = (s.clone(), caller.clone(), key.clone(), access.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let mut p = s.locked_partner(tx, &campaign, id).await?;
                check_version(expected, p.version)?;
                s.record_access_on(tx, &cx, &campaign, &mut p, &access)
                    .await?;
                Ok(id)
            })
        })
        .await
    }

    pub(crate) async fn apply_record_access_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        a: ApplyRecordAccess,
    ) -> Result<ApplyOutcome, Failure> {
        self.enabled(cx)?;
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let which = repo::parse_key(&a.campaign).ok_or(CampaignsError::NotFound)?;
        let campaign = repo::read_campaign(tx, cx.principal(), which, true).await?;
        require_row(cx, Action::Write, &campaign.guard())?;
        let team = repo::team(tx, campaign.id).await?;
        if !role_of(cx, &campaign, &team).edits() {
            return Err(CampaignsError::Forbidden.into());
        }
        require_open(&campaign)?;
        let mut p = self.locked_partner(tx, &campaign, a.partner_id).await?;
        // A replay returns what was done, whatever the partner is now.
        if let Some(done) = ledger::recorded(tx, a.proposal_id, RECORD_ACCESS_OP).await? {
            let done: RecordedAccess = serde_json::from_value(done).map_err(unavailable)?;
            return Ok(ApplyOutcome::Applied(done));
        }
        if p.version != a.expected_version {
            return Ok(ApplyOutcome::Stale { current: p.version });
        }
        let access = prep_access(&a.access)?;
        ledger::lock(tx, a.proposal_id, RECORD_ACCESS_OP).await?;
        // The pending marker of this proposal goes in the same save (CM5b decision D3).
        if p.access_proposal_key.is_some() && p.access_proposal_key == a.proposal_key {
            p.access_proposal_key = None;
        }
        let previous: Option<Access> = p.access.as_ref().map(stored).transpose()?;
        self.record_access_on(tx, cx, &campaign, &mut p, &access)
            .await?;
        let done = RecordedAccess {
            partner_id: p.id,
            version: p.version,
            stage: stage_of(&p)?,
            previous,
        };
        let value = serde_json::to_value(&done).map_err(unavailable)?;
        ledger::record(tx, a.proposal_id, RECORD_ACCESS_OP, &value).await?;
        if let Some(proposal_key) = &a.proposal_key {
            repo::insert_agent_action(
                tx,
                &repo::AgentAction {
                    campaign: Some(campaign.id),
                    action: "partner_record_access",
                    outcome: "applied",
                    proposal_key: Some(proposal_key),
                    on_behalf_of: cx.principal().user_id.as_uuid(),
                    actor: serde_json::to_value(cx.actor()).map_err(unavailable)?,
                    at: cx.now(),
                },
            )
            .await?;
        }
        Ok(ApplyOutcome::Applied(done))
    }

    async fn create_link_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        input: NewPartnerLink,
    ) -> Result<(Uuid, repo::LinkRow, Vec<String>), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, input) = (s.clone(), caller.clone(), key.clone(), input.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let mut p = s.locked_partner(tx, &campaign, id).await?;
                if p.link_code.is_some() {
                    return Err(CampaignsError::PartnerLinkExists.into());
                }
                let placement = crate::slug::derive(&p.outlet);
                let prepared = s.prep_link(&NewTrackedLink {
                    destination_url: input.destination_url.clone(),
                    utm_source: "partner".to_owned(),
                    utm_medium: "referral".to_owned(),
                    utm_term: None,
                    channel: Some("partner".to_owned()),
                    placement: Some(placement),
                    partner_ref: Some(p.id.to_string()),
                    code: None,
                })?;
                let link = s
                    .insert_prepared_link(tx, &cx, &campaign, &prepared)
                    .await?;
                p.link_code = Some(link.code.clone());
                touched(&cx, &mut p)?;
                prepo::save_partner(tx, &p).await?;
                prepo::insert_event(
                    tx,
                    p.id,
                    &history(
                        &cx,
                        PartnerEventKind::Link,
                        None,
                        None,
                        "Made the tracked link",
                    ),
                )
                .await?;
                let mut e = payload(&campaign, &p, PartnerChange::Link);
                e.fields = vec![change("link_code", Value::Null, json!(link.code))];
                s.emit_partner(tx, &campaign, &e).await?;
                Ok((id, link, prepared.warnings))
            })
        })
        .await
    }

    async fn partner_delete_in(&self, cx: &Ctx, key: &str, id: Uuid) -> Result<(), Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            return Err(CampaignsError::AgentUnsupported.into());
        }
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key) = (s.clone(), caller.clone(), key.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                prepo::delete_partner(tx, p.id).await?;
                if let Some(person) = &p.person_key {
                    s.graph_partner_link(tx, &campaign, person, false).await?;
                }
                s.emit_partner(
                    tx,
                    &campaign,
                    &payload(&campaign, &p, PartnerChange::Removed),
                )
                .await
            })
        })
        .await
    }

    async fn set_proposal_in(
        &self,
        cx: &Ctx,
        key: &str,
        id: Uuid,
        proposal: Option<ProposalRef>,
    ) -> Result<Uuid, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let (s, caller, key) = (self.clone(), cx.clone(), key.to_owned());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, key, proposal) = (s.clone(), caller.clone(), key.clone(), proposal.clone());
            Box::pin(async move {
                let (campaign, _) = s.writable(tx, &cx, &key).await?;
                let p = s.locked_partner(tx, &campaign, id).await?;
                let new = proposal.map(|p| p.key);
                // A pointer, not content: the version stays (CM5b decision D3).
                if new != p.access_proposal_key {
                    prepo::set_marker(
                        tx,
                        p.id,
                        new.as_deref(),
                        cx.actor().user_id().as_uuid(),
                        cx.now(),
                    )
                    .await?;
                }
                Ok(id)
            })
        })
        .await
    }

    /// The `upsert_partner` update: a patch, a stage move or both as one atomic change; audited as
    /// each operation it contains.
    pub(crate) async fn change_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        patch: Option<PartnerPatch>,
        input: Option<MoveStage>,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError> {
        let both = patch.is_some() && input.is_some();
        let action = if patch.is_some() {
            "partner_update"
        } else {
            "partner_move"
        };
        let done = self
            .change_in(cx, campaign, id, patch, input, expected)
            .await;
        let r = self.written(cx, action, campaign, done).await;
        if both {
            self.audit_agent(cx, "partner_move", Some(campaign), AuditOutcome::plain(&r))
                .await;
        }
        r
    }

    /// A mutation, read back and audited for agents.
    async fn written(
        &self,
        cx: &Ctx,
        action: &str,
        key: &str,
        done: Result<Uuid, Failure>,
    ) -> Result<Partner, CampaignsError> {
        let r = match done {
            Ok(id) => self.view_one(cx, key, id).await,
            Err(e) => Err(e.into()),
        };
        self.audit_agent(cx, action, Some(key), AuditOutcome::plain(&r))
            .await;
        r
    }
}

#[async_trait]
impl PartnersService for Service {
    async fn list_partners(
        &self,
        cx: &Ctx,
        campaign: &str,
        query: PartnerQuery,
    ) -> Result<PartnerPage, CampaignsError> {
        Ok(self.partner_list_in(cx, campaign, query).await?)
    }

    async fn partner_campaign(
        &self,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<PartnerCampaign, CampaignsError> {
        Ok(self.partner_campaign_in(cx, id).await?)
    }

    async fn partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
    ) -> Result<PartnerDetail, CampaignsError> {
        Ok(self.detail_in(cx, campaign, id).await?)
    }

    async fn create_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        input: NewPartner,
    ) -> Result<Partner, CampaignsError> {
        let done = self.partner_create_in(cx, campaign, input).await;
        self.written(cx, "partner_create", campaign, done).await
    }

    async fn update_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        patch: PartnerPatch,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError> {
        let done = self
            .partner_update_in(cx, campaign, id, patch, expected)
            .await;
        self.written(cx, "partner_update", campaign, done).await
    }

    async fn delete_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
    ) -> Result<(), CampaignsError> {
        let r = self
            .partner_delete_in(cx, campaign, id)
            .await
            .map_err(CampaignsError::from);
        self.audit_agent(
            cx,
            "partner_delete",
            Some(campaign),
            AuditOutcome::plain(&r),
        )
        .await;
        r
    }

    async fn move_partner(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: MoveStage,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError> {
        let done = self.move_in(cx, campaign, id, input, expected).await;
        self.written(cx, "partner_move", campaign, done).await
    }

    async fn record_access(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: AccessInput,
        expected: Option<Version>,
    ) -> Result<Partner, CampaignsError> {
        let done = self
            .record_access_in(cx, campaign, id, input, expected)
            .await;
        self.written(cx, "partner_record_access", campaign, done)
            .await
    }

    async fn create_partner_link(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: NewPartnerLink,
    ) -> Result<PartnerLinkResult, CampaignsError> {
        let done = self.create_link_in(cx, campaign, id, input).await;
        let (id, link, warnings) = match done {
            Ok(v) => v,
            Err(e) => {
                let e = CampaignsError::from(e);
                self.audit_agent(
                    cx,
                    "partner_link",
                    Some(campaign),
                    AuditOutcome::plain::<()>(&Err(e.clone())),
                )
                .await;
                return Err(e);
            }
        };
        let partner = self.written(cx, "partner_link", campaign, Ok(id)).await?;
        Ok(PartnerLinkResult {
            partner,
            link: super::links::link_view(&link)?,
            warnings,
        })
    }

    async fn add_feedback(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        input: wrapt_campaigns_api::NewFeedback,
    ) -> Result<PartnerFeedback, CampaignsError> {
        self.add_feedback_impl(cx, campaign, id, input).await
    }

    async fn delete_feedback(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<(), CampaignsError> {
        self.delete_feedback_impl(cx, campaign, id, feedback).await
    }

    async fn feedback_to_task(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
        input: wrapt_campaigns_api::FeedbackToTask,
    ) -> Result<PartnerFeedback, CampaignsError> {
        self.feedback_to_task_impl(cx, campaign, id, feedback, input)
            .await
    }

    async fn feedback_to_product(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        feedback: Uuid,
    ) -> Result<PartnerFeedback, CampaignsError> {
        self.feedback_to_product_impl(cx, campaign, id, feedback)
            .await
    }

    async fn set_access_proposal(
        &self,
        cx: &Ctx,
        campaign: &str,
        id: Uuid,
        proposal: Option<ProposalRef>,
    ) -> Result<Partner, CampaignsError> {
        let done = self.set_proposal_in(cx, campaign, id, proposal).await?;
        self.view_one(cx, campaign, done).await
    }
}
