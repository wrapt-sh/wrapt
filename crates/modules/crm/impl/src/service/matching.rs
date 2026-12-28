//! Matching (CC4 D9, ADR-0082, C4 and C6): `resolve_company`, `resolve_person`,
//! `match_participants`, overrides, and company suggestions with their Inbox item.
//!
//! Order of a company resolution: domain rules (internal, ignored, free-mail, disposable: no
//! company), then a hand-made override, then an exact company domain, else an unknown business
//! domain. An erased person is never recreated (D17): the erased check comes before any lookup.
//! Every decision `match_participants` takes is recorded in `crm.match_decision`; overrides are
//! never reverted.

use std::collections::BTreeSet;

use serde_json::json;
use sqlx::{QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Timestamp, principal::Principal, principal::Role};
use wrapt_crm_api::{
    AddSuggestion, COMPANY, Company, CompanyResolution, CompanyUpdatedV1, CreateCompany,
    CreatePerson, CreatePolicy, CrmError, EmailInput, EntityRef, FieldChange, MatchOverride,
    MatchRequest, MatchRule, MatchedCompany, Matches, NewCompanyDeal, Origin, PERSON,
    PersonChangesV1, PersonResolution, PersonUpdatedV1, Relationship, Resolution, SetMatchOverride,
    SubjectKind, SuggestedDomain, Suggestion, SuggestionState,
};
use wrapt_db::Tx;
use wrapt_directory_api::EntityKind;
use wrapt_shell_api::{InboxDraft, PrimaryAction};

use super::{
    Failure, Service, acl_snapshot, agent_create, companies, in_tx, invalid, is_agent,
    people::Prepared, unavailable, view,
};
use crate::{
    directory::{mirror, rules},
    matching::{
        erased,
        normalize::{
            NormalizedEmail, derive_name, normalize_domain, normalize_email, normalize_host,
            normalize_website,
        },
    },
    pii,
    repo::{self, Which},
};

pub(crate) mod web_intake;

/// The Inbox type raised for an unknown business domain.
pub(crate) const SUGGESTED: &str = "crm.company_suggested";

/// What a mail recipient resolves to (the mail feed).
#[derive(Debug, Clone)]
pub(crate) struct Recipient {
    /// The matched person's id and name.
    pub(crate) person: Option<(Uuid, String)>,
    /// The company ids the person is affiliated with and the address's domain company.
    pub(crate) companies: Vec<Uuid>,
}

/// An address or a domain, normalised.
#[derive(Debug, Clone)]
struct Who {
    email: Option<NormalizedEmail>,
    /// The host as written, without `www.`.
    host: String,
    /// The registrable domain.
    domain: String,
}

fn who_of(input: &str, pointer: &str) -> Result<Who, CrmError> {
    let bad = || {
        invalid(
            pointer,
            "The value must be a domain such as kestrel-robotics.example or an email address.",
        )
    };
    if input.contains('@') {
        let email = normalize_email(input).map_err(|_| bad())?;
        let domain = normalize_domain(&email.domain).map_err(|_| bad())?;
        Ok(Who {
            host: email.domain.clone(),
            domain,
            email: Some(email),
        })
    } else {
        Ok(Who {
            host: normalize_host(input).map_err(|_| bad())?,
            domain: normalize_domain(input).map_err(|_| bad())?,
            email: None,
        })
    }
}

fn rule_str(rule: MatchRule) -> String {
    serde_json::to_value(rule)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// A company found by a lookup.
#[derive(Debug, Clone)]
pub(crate) struct Hit {
    pub(crate) id: Uuid,
    number: i64,
    name: String,
    relationship: Option<Relationship>,
    /// The row is one the Directory wrote and the CRM has not adopted (see [`repo::adopted`]).
    unadopted: bool,
}

impl Hit {
    fn key(&self) -> String {
        format!("{COMPANY}-{}", self.number)
    }
    fn entity(&self) -> EntityRef {
        EntityRef {
            key: self.key(),
            name: self.name.clone(),
        }
    }
}

enum Lookup {
    Missing,
    /// The company exists but the caller cannot read it.
    Hidden,
    Found(Hit),
}

/// The number of the company that survives the company `number`: its own, or the one it was
/// merged into.
async fn canonical_number(tx: &mut Tx, number: i64) -> Result<i64, Failure> {
    let id: Option<Uuid> = sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(number)
        .fetch_optional(&mut **tx)
        .await?;
    let Some(id) = id else { return Ok(number) };
    let survivor = repo::canonical_company(tx, id).await?;
    if survivor == id {
        return Ok(number);
    }
    let n: Option<i64> = sqlx::query_scalar("SELECT number FROM crm.company WHERE id = $1")
        .bind(survivor)
        .fetch_optional(&mut **tx)
        .await?;
    Ok(n.unwrap_or(number))
}

/// The company a lookup condition names, with its effective relationship (the hand-set value,
/// else prospect while a deal is open).
async fn company_lookup(
    tx: &mut Tx,
    p: &Principal,
    project: Uuid,
    domain: Option<&str>,
    number: Option<i64>,
) -> Result<Lookup, Failure> {
    // A key that names a merged company is its survivor (CC6 D5a); the share lock waits for a
    // running merge.
    let number = match number {
        Some(n) => Some(canonical_number(tx, n).await?),
        None => None,
    };
    let mut q = QueryBuilder::new(
        "SELECT c.id, c.number, c.name, c.relationship, c.origin = 'directory' AS unadopted, \
         EXISTS(SELECT 1 FROM crm.deal d \
         WHERE d.company_id = c.id AND d.status = 'open' AND d.deleted_at IS NULL) AS open_deal, (",
    );
    repo::visible_any(&mut q, p, "c")?;
    q.push(") AS readable FROM crm.company c ");
    if let Some(domain) = domain {
        q.push("JOIN crm.company_domain cd ON cd.company_id = c.id WHERE cd.domain = ")
            .push_bind(domain.to_owned());
    } else {
        q.push("WHERE c.number = ").push_bind(number.unwrap_or(-1));
    }
    q.push(" AND c.deleted_at IS NULL AND c.status <> 'merged' AND ");
    repo::push_in_project(&mut q, "c.project_id", project);
    q.push(" ORDER BY c.number LIMIT 1");
    let Some(row) = q.build().fetch_optional(&mut **tx).await? else {
        return Ok(Lookup::Missing);
    };
    if !row.try_get::<bool, _>("readable")? {
        return Ok(Lookup::Hidden);
    }
    let set: Option<String> = row.try_get("relationship")?;
    let relationship = match set.as_deref() {
        Some(r) => Relationship::parse(r),
        None if row.try_get::<bool, _>("open_deal")? => Some(Relationship::Prospect),
        None => None,
    };
    Ok(Lookup::Found(Hit {
        id: row.try_get("id")?,
        number: row.try_get("number")?,
        name: row.try_get("name")?,
        relationship,
        unadopted: row.try_get("unadopted")?,
    }))
}

/// A company resolution with the row behind it.
struct Resolved {
    resolution: CompanyResolution,
    hit: Option<Hit>,
}

impl Resolved {
    fn none(rule: MatchRule) -> Self {
        Self {
            resolution: CompanyResolution {
                company: None,
                rule,
                relationship: None,
            },
            hit: None,
        }
    }
    fn found(hit: Hit, rule: MatchRule) -> Self {
        Self {
            resolution: CompanyResolution {
                company: Some(hit.entity()),
                rule,
                relationship: hit.relationship,
            },
            hit: Some(hit),
        }
    }
}

/// A person found by email.
pub(crate) struct PersonHit {
    pub(crate) id: Uuid,
    number: i64,
    name: String,
    pub(crate) readable: bool,
    rule: MatchRule,
    /// The row is one the Directory wrote and the CRM has not adopted (see [`repo::adopted`]).
    pub(crate) unadopted: bool,
}

impl PersonHit {
    fn entity(&self) -> EntityRef {
        EntityRef {
            key: format!("{PERSON}-{}", self.number),
            name: self.name.clone(),
        }
    }
}

fn is_free_text(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| n.chars().take(200).collect())
}

/// A readable name for a person met only by address: `jonas.example` becomes "Jonas Example".
fn name_from_local(email: &str) -> String {
    let local = email.split('@').next().unwrap_or(email);
    let name: Vec<String> = local
        .split(['.', '_', '-', '+'])
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut c = w.chars();
            c.next().map_or_else(String::new, |f| {
                f.to_uppercase().chain(c).collect::<String>()
            })
        })
        .collect();
    let name = name.join(" ");
    if name.is_empty() {
        "Unknown contact".to_owned()
    } else {
        name.chars().take(200).collect()
    }
}

impl Service {
    // ------------------------------------------------------------------------- lookups

    async fn company_for(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        who: &Who,
    ) -> Result<Resolved, Failure> {
        let mut kinds: BTreeSet<String> = BTreeSet::new();
        let internal = self
            .deps
            .identity
            .config()
            .workspace_domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&who.host) || d.eq_ignore_ascii_case(&who.domain));
        if internal {
            kinds.insert("internal".to_owned());
        }
        let rows: Vec<String> =
            sqlx::query_scalar("SELECT kind FROM crm.domain_rule WHERE pattern = ANY($1)")
                .bind(vec![who.host.clone(), who.domain.clone()])
                .fetch_all(&mut **tx)
                .await?;
        kinds.extend(rows);
        for (kind, rule) in [
            ("internal", MatchRule::Internal),
            ("ignored", MatchRule::Ignored),
            ("free_mail", MatchRule::FreeMail),
            ("disposable", MatchRule::Disposable),
        ] {
            if kinds.contains(kind) {
                return Ok(Resolved::none(rule));
            }
        }
        let over = sqlx::query(
            "SELECT target_ref FROM crm.match_override \
             WHERE (subject_kind = 'email' AND subject_key = $1) \
                OR (subject_kind = 'domain' AND subject_key = $2) \
             ORDER BY (subject_kind = 'email') DESC LIMIT 1",
        )
        .bind(who.email.as_ref().map_or("", |e| e.email.as_str()))
        .bind(&who.domain)
        .fetch_optional(&mut **tx)
        .await?;
        if let Some(row) = over {
            let target: Option<String> = row.try_get("target_ref")?;
            let Some(target) = target else {
                return Ok(Resolved::none(MatchRule::Override));
            };
            if let Some(Which::Number(n)) = repo::parse_key(COMPANY, &target)
                && let Lookup::Found(hit) =
                    company_lookup(tx, cx.principal(), project, None, Some(n)).await?
            {
                return Ok(Resolved::found(hit, MatchRule::Override));
            }
        }
        Ok(
            match company_lookup(tx, cx.principal(), project, Some(&who.domain), None).await? {
                // A company that only a creation source made is unknown here: what a meeting or a
                // sign-up creates does not depend on the switch of that source.
                Lookup::Found(hit)
                    if hit.unadopted && !self.source_made(tx, &[hit.id]).await?.is_empty() =>
                {
                    Resolved::none(MatchRule::UnknownBusinessDomain)
                }
                Lookup::Found(hit) => Resolved::found(hit, MatchRule::DomainExact),
                Lookup::Hidden => Resolved::none(MatchRule::NoMatch),
                Lookup::Missing => Resolved::none(MatchRule::UnknownBusinessDomain),
            },
        )
    }

    /// Which of these unadopted records exist only because a creation source made them (ADR-0126
    /// section 6). The CRM adopts such a record only when it would create it itself, and until
    /// then does not know it.
    pub(crate) async fn source_made(
        &self,
        tx: &mut Tx,
        unadopted: &[Uuid],
    ) -> Result<BTreeSet<Uuid>, Failure> {
        if unadopted.is_empty() {
            return Ok(BTreeSet::new());
        }
        Ok(self
            .dir()
            .source_made(tx, unadopted)
            .await?
            .into_keys()
            .collect())
    }

    /// The answer of a write that gave one of `values` (domains or addresses) to the record
    /// `which`. Refused because a record that only a creation source made holds the value, the
    /// CRM did not show that record, so nobody could act on the refusal: it is adopted now, and
    /// the answer names it for the person to open or merge.
    pub(crate) async fn name_source_made<T>(
        &self,
        cx: &Ctx,
        kind: EntityKind,
        which: Which,
        values: &[String],
        outcome: Result<T, Failure>,
    ) -> Result<T, Failure> {
        if values.is_empty()
            || !matches!(
                outcome,
                Err(Failure::Error(CrmError::Conflict { .. })
                    | Failure::Db(wrapt_db::DbError::Conflict { .. }))
            )
        {
            return outcome;
        }
        let (number, id) = match which {
            Which::Number(n) => (n, Uuid::nil()),
            Which::Id(id) => (-1, id),
        };
        let sql = match kind {
            EntityKind::Organization => {
                "SELECT h.id, h.number FROM crm.company o \
                 JOIN crm.company h ON h.project_id IS NOT DISTINCT FROM o.project_id AND h.id <> o.id \
                 JOIN crm.company_domain v ON v.company_id = h.id \
                 WHERE (o.number = $1 OR o.id = $2) AND v.domain = ANY($3) \
                   AND h.origin = $4 AND h.deleted_at IS NULL ORDER BY h.number"
            }
            EntityKind::Person => {
                "SELECT h.id, h.number FROM crm.person o \
                 JOIN crm.person h ON h.project_id IS NOT DISTINCT FROM o.project_id AND h.id <> o.id \
                 JOIN crm.person_email v ON v.person_id = h.id \
                 WHERE (o.number = $1 OR o.id = $2) AND v.email = ANY($3) \
                   AND h.origin = $4 AND h.deleted_at IS NULL ORDER BY h.number"
            }
        };
        let mut tx = self.begin(cx).await?;
        let holders: Vec<(Uuid, i64)> = sqlx::query_as(sql)
            .bind(number)
            .bind(id)
            .bind(values)
            .bind(repo::UNADOPTED_ORIGIN)
            .fetch_all(&mut *tx)
            .await?;
        let ids: Vec<Uuid> = holders.iter().map(|h| h.0).collect();
        let made = self.source_made(&mut tx, &ids).await?;
        let Some((id, number)) = holders.into_iter().find(|h| made.contains(&h.0)) else {
            return outcome;
        };
        let origin = super::companies::origin_of(cx, None);
        let prefix = match kind {
            EntityKind::Organization => {
                self.adopt_company(&mut tx, cx, id, origin).await?;
                COMPANY
            }
            EntityKind::Person => {
                self.adopt_person(&mut tx, cx, id, origin).await?;
                PERSON
            }
        };
        tx.commit().await?;
        Err(CrmError::Conflict {
            existing: Some(format!("{prefix}-{number}")),
        }
        .into())
    }

    /// The person of an address, the address exactly and then its normalised key. A person that
    /// only a creation source made is unknown here, as a company is in
    /// [`company_for`](Self::company_for).
    pub(crate) async fn person_for(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        n: &NormalizedEmail,
    ) -> Result<Option<PersonHit>, Failure> {
        for (column, key, rule) in [
            ("e.email", &n.email, MatchRule::EmailExact),
            ("e.match_key", &n.match_key, MatchRule::EmailNormalised),
        ] {
            let mut q = QueryBuilder::new(
                "SELECT p.id, p.number, p.full_name, p.origin = 'directory' AS unadopted, (",
            );
            repo::visible_any(&mut q, cx.principal(), "p")?;
            q.push(format!(
                ") AS readable FROM crm.person_email e JOIN crm.person p ON p.id = e.person_id \
                 WHERE {column} = "
            ))
            .push_bind(key.clone())
            .push(" AND p.deleted_at IS NULL AND p.status = 'active' AND ");
            repo::push_in_project(&mut q, "p.project_id", project);
            q.push(" ORDER BY p.number");
            let mut hits = Vec::new();
            for row in q.build().fetch_all(&mut **tx).await? {
                hits.push(PersonHit {
                    id: row.try_get("id")?,
                    number: row.try_get("number")?,
                    name: row
                        .try_get::<Option<String>, _>("full_name")?
                        .unwrap_or_default(),
                    readable: row.try_get("readable")?,
                    rule,
                    unadopted: row.try_get("unadopted")?,
                });
            }
            let unadopted: Vec<Uuid> = hits.iter().filter(|h| h.unadopted).map(|h| h.id).collect();
            let made = self.source_made(tx, &unadopted).await?;
            if let Some(hit) = hits.into_iter().find(|h| !made.contains(&h.id)) {
                return Ok(Some(hit));
            }
        }
        Ok(None)
    }

    /// Adopts a person the Directory wrote and the CRM has not adopted (ADR-0126 section 15, DR5a):
    /// gives it `origin`, the one this path would have created it with, in the caller's
    /// transaction, and mirrors it as any CRM write. A row that is already adopted is left as it is.
    pub(crate) async fn adopt_person(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        origin: Origin,
    ) -> Result<(), Failure> {
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let done = sqlx::query(
            "UPDATE crm.person SET origin = $2, version = version + 1, updated_at = $3, \
             updated_by = $4, updated_via = $5 WHERE id = $1 AND origin = $6",
        )
        .bind(id)
        .bind(origin.as_str())
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(actor)
        .bind(repo::UNADOPTED_ORIGIN)
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() > 0 {
            self.dir().take_over(tx, id).await?;
            mirror::mirror_person(tx, self.dir(), id).await?;
            // The record is now the CRM's: the same change event as any update, so search, the
            // analytics sync and the activity feed see it.
            let r = repo::read_person_any(tx, cx.principal(), Which::Id(id), false).await?;
            self.emit(
                tx,
                "crm.person.updated",
                &r.key(),
                r.id,
                r.version,
                &PersonUpdatedV1 {
                    changes: PersonChangesV1::default(),
                },
                acl_snapshot(&r.guard())?,
                serde_json::Map::new(),
            )
            .await?;
        }
        Ok(())
    }

    /// [`adopt_person`](Self::adopt_person) for a company.
    pub(crate) async fn adopt_company(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        origin: Origin,
    ) -> Result<(), Failure> {
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let done = sqlx::query(
            "UPDATE crm.company SET origin = $2, version = version + 1, updated_at = $3, \
             updated_by = $4, updated_via = $5 WHERE id = $1 AND origin = $6",
        )
        .bind(id)
        .bind(origin.as_str())
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(actor)
        .bind(repo::UNADOPTED_ORIGIN)
        .execute(&mut **tx)
        .await?;
        if done.rows_affected() > 0 {
            self.dir().take_over(tx, id).await?;
            mirror::mirror_company_row(tx, self.dir(), id).await?;
            let r = repo::read_company_any(tx, cx.principal(), Which::Id(id), true, false).await?;
            let mut changes = std::collections::BTreeMap::new();
            changes.insert(
                "origin".to_owned(),
                FieldChange {
                    from: json!(repo::UNADOPTED_ORIGIN),
                    to: json!(origin.as_str()),
                },
            );
            self.emit(
                tx,
                "crm.company.updated",
                &r.key(),
                r.id,
                r.version,
                &CompanyUpdatedV1 { changes },
                acl_snapshot(&r.guard())?,
                super::companies::facets(&r),
            )
            .await?;
        }
        Ok(())
    }

    /// Adopts the company of a resolution when the CRM has not adopted it yet.
    async fn adopt_hit(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &Resolved,
        origin: Origin,
    ) -> Result<(), Failure> {
        match &company.hit {
            Some(hit) if hit.unadopted => self.adopt_company(tx, cx, hit.id, origin).await,
            _ => Ok(()),
        }
    }

    /// Adds the affiliation of `person` to `company` when it is absent; an existing one, current
    /// or former, is left as it is (affiliations are never ended automatically).
    async fn gain_affiliation(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        person: Uuid,
        company: Uuid,
        origin: Origin,
    ) -> Result<(), Failure> {
        let present: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM crm.affiliation WHERE person_id = $1 AND company_id = $2)",
        )
        .bind(person)
        .bind(company)
        .fetch_one(&mut **tx)
        .await?;
        if present {
            return Ok(());
        }
        let row = repo::read_company(tx, cx.principal(), Which::Id(company), false, true).await?;
        let before = super::people::contact_keys(tx, company).await?;
        sqlx::query(
            "INSERT INTO crm.affiliation (person_id, company_id, title, is_current, \
             is_primary_contact, source, created_at) VALUES ($1,$2,NULL,true,false,$3,$4)",
        )
        .bind(person)
        .bind(company)
        .bind(origin.as_str())
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        self.sync_affiliation(tx, person, company, true).await?;
        self.contacts_changed(tx, cx, &row, &before).await
    }

    /// The person for `n` within an open transaction. `company` is the resolution of the
    /// address's company. A matched person gains the affiliation and a new one is created only
    /// under [`CreatePolicy::IfCompanyKnown`] (or, without an affiliation when no company is
    /// known, [`CreatePolicy::Always`]); [`CreatePolicy::Never`] writes nothing. `origin` is the
    /// created person's origin and the affiliation's source.
    #[allow(clippy::too_many_arguments)]
    async fn person_core(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        n: &NormalizedEmail,
        display_name: Option<&str>,
        create: CreatePolicy,
        company: &Resolved,
        origin: Origin,
    ) -> Result<(PersonResolution, Option<Uuid>), Failure> {
        let writes = create != CreatePolicy::Never;
        if erased::is_erased(tx, &n.match_key).await? {
            return Ok((
                PersonResolution {
                    person: None,
                    company: None,
                    rule: MatchRule::Erased,
                    created: false,
                },
                None,
            ));
        }
        if let Some(hit) = self.person_for(tx, cx, project, n).await? {
            // A call that writes and finds a record the CRM has not adopted adopts it (and the
            // company it works under), so today's rules keep showing it. A read-only call
            // (`Never`) leaves it as it is; the caller adopts where it writes anyway.
            if writes && hit.readable {
                if hit.unadopted {
                    self.adopt_directory_person(tx, cx, hit.id, origin, false)
                        .await?;
                }
                self.adopt_hit(tx, cx, company, origin).await?;
            }
            if writes
                && hit.readable
                && let Some(c) = &company.hit
            {
                self.gain_affiliation(tx, cx, hit.id, c.id, origin).await?;
            }
            return Ok((
                PersonResolution {
                    person: hit.readable.then(|| hit.entity()),
                    company: company.resolution.company.clone(),
                    rule: hit.rule,
                    created: false,
                },
                hit.readable.then_some(hit.id),
            ));
        }
        // `IfCompanyKnown` needs the company; `Always` creates an unaffiliated person without one.
        if writes && (create == CreatePolicy::Always || company.hit.is_some()) {
            self.adopt_hit(tx, cx, company, origin).await?;
            let name = is_free_text(display_name).unwrap_or_else(|| name_from_local(&n.email));
            let input = CreatePerson {
                full_name: name.clone(),
                emails: vec![EmailInput {
                    email: n.email.clone(),
                    primary: true,
                }],
                origin: Some(origin),
                ..CreatePerson::default()
            };
            let prepared = Prepared::matched(&name, &n.email, &n.match_key);
            let row = self
                .create_person_tx(
                    tx,
                    cx,
                    &input,
                    &prepared,
                    company.hit.as_ref().map(Hit::key),
                    project,
                )
                .await?;
            if let Some(c) = &company.hit {
                self.gain_affiliation(tx, cx, row.id, c.id, origin).await?;
            }
            return Ok((
                PersonResolution {
                    person: Some(EntityRef {
                        key: row.key(),
                        name,
                    }),
                    company: company.resolution.company.clone(),
                    rule: MatchRule::Created,
                    created: true,
                },
                Some(row.id),
            ));
        }
        let rule = if company.hit.is_some() {
            MatchRule::NoMatch
        } else {
            company.resolution.rule
        };
        Ok((
            PersonResolution {
                person: None,
                company: company.resolution.company.clone(),
                rule,
                created: false,
            },
            None,
        ))
    }

    /// What a mail recipient resolves to, for the mail feed: the matched person (never created)
    /// and the companies they are currently affiliated with, plus the company of the address's
    /// domain. An address that is not valid, or of an erased person, matches nothing.
    pub(crate) async fn recipient_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        address: &str,
    ) -> Result<Recipient, Failure> {
        let none = Recipient {
            person: None,
            companies: Vec::new(),
        };
        let Ok(n) = normalize_email(address) else {
            return Ok(none);
        };
        let Ok(domain) = normalize_domain(&n.domain) else {
            return Ok(none);
        };
        if erased::is_erased(tx, &n.match_key).await? {
            return Ok(none);
        }
        let who = Who {
            host: n.domain.clone(),
            domain,
            email: Some(n.clone()),
        };
        let mut companies: Vec<Uuid> = Vec::new();
        let person = self
            .person_for(tx, cx, project, &n)
            .await?
            .map(|hit| (hit.id, hit.name));
        if let Some((id, _)) = &person {
            let affiliated: Vec<Uuid> = sqlx::query_scalar(
                "SELECT company_id FROM crm.affiliation WHERE person_id = $1 AND is_current \
                 ORDER BY created_at, company_id",
            )
            .bind(id)
            .fetch_all(&mut **tx)
            .await?;
            companies.extend(affiliated);
        }
        if let Some(hit) = self.company_for(tx, cx, project, &who).await?.hit
            && !companies.contains(&hit.id)
        {
            companies.push(hit.id);
        }
        Ok(Recipient { person, companies })
    }

    // ------------------------------------------------------------------- public calls

    pub(crate) async fn resolve_company_in(
        &self,
        cx: &Ctx,
        domain_or_email: &str,
    ) -> Result<CompanyResolution, Failure> {
        self.module_access(cx, Action::Read)?;
        let who = who_of(domain_or_email, "/domain_or_email")?;
        let project = self.project(cx, false).await?;
        let mut tx = self.begin(cx).await?;
        let resolved = self.company_for(&mut tx, cx, project, &who).await?;
        tx.rollback().await?;
        Ok(resolved.resolution)
    }

    pub(crate) async fn resolve_person_in(
        &self,
        cx: &Ctx,
        email: &str,
        display_name: Option<&str>,
        create: CreatePolicy,
    ) -> Result<PersonResolution, Failure> {
        self.module_access(
            cx,
            if create != CreatePolicy::Never {
                Action::Write
            } else {
                Action::Read
            },
        )?;
        let n = normalize_email(email)
            .map_err(|_| invalid("/email", "The value must be an email address."))?;
        let who = Who {
            host: n.domain.clone(),
            domain: normalize_domain(&n.domain)
                .map_err(|_| invalid("/email", "The value must be an email address."))?,
            email: Some(n.clone()),
        };
        let project = self.project(cx, create != CreatePolicy::Never).await?;
        let (s, caller) = (self.clone(), cx.clone());
        let display = display_name.map(str::to_owned);
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, n, who, display) = (
                s.clone(),
                caller.clone(),
                n.clone(),
                who.clone(),
                display.clone(),
            );
            Box::pin(async move {
                let company = s.company_for(tx, &cx, project, &who).await?;
                Ok(s.person_core(
                    tx,
                    &cx,
                    project,
                    &n,
                    display.as_deref(),
                    create,
                    &company,
                    Origin::Meeting,
                )
                .await?
                .0)
            })
        })
        .await
    }

    /// `GET /crm/resolve`: a read; by email only with `dc:crm.pii`.
    pub(crate) async fn resolve_rest(
        &self,
        cx: &Ctx,
        email: Option<&str>,
        domain: Option<&str>,
    ) -> Result<Resolution, Failure> {
        self.module_access(cx, Action::Read)?;
        match (email, domain) {
            (Some(email), _) => {
                if !pii::can_see(cx.principal()) {
                    return Err(CrmError::Forbidden.into());
                }
                let n = normalize_email(email)
                    .map_err(|_| invalid("/email", "The value must be an email address."))?;
                let who = who_of(email, "/email")?;
                let project = self.project(cx, false).await?;
                let mut tx = self.begin(cx).await?;
                let company = self.company_for(&mut tx, cx, project, &who).await?;
                let (person, _) = self
                    .person_core(
                        &mut tx,
                        cx,
                        project,
                        &n,
                        None,
                        CreatePolicy::Never,
                        &company,
                        Origin::Meeting,
                    )
                    .await?;
                tx.rollback().await?;
                Ok(Resolution {
                    company: person.company.or(company.resolution.company),
                    person: person.person,
                    rule: if person.rule == MatchRule::NoMatch {
                        company.resolution.rule
                    } else {
                        person.rule
                    },
                })
            }
            (None, Some(domain)) => {
                let who = who_of(domain, "/domain")?;
                let project = self.project(cx, false).await?;
                let mut tx = self.begin(cx).await?;
                let company = self.company_for(&mut tx, cx, project, &who).await?;
                tx.rollback().await?;
                Ok(Resolution {
                    company: company.resolution.company,
                    person: None,
                    rule: company.resolution.rule,
                })
            }
            (None, None) => Err(invalid("/domain", "Give an email or a domain.").into()),
        }
    }

    // ------------------------------------------------------------ match_participants

    #[allow(clippy::too_many_arguments)]
    async fn decide(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        kind: &str,
        key: &str,
        caller_ref: &str,
        result: Option<&str>,
        rule: MatchRule,
    ) -> Result<(), Failure> {
        sqlx::query(
            "INSERT INTO crm.match_decision (id, subject_kind, subject_key, caller, caller_ref, \
             result_ref, rule, at) VALUES ($1,$2,$3,$4,$5,$6,$7,$8)",
        )
        .bind(Uuid::now_v7())
        .bind(kind)
        .bind(key)
        .bind(cx.actor().kind().as_str())
        .bind(caller_ref)
        .bind(result)
        .bind(rule_str(rule))
        .bind(cx.now())
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    pub(crate) async fn match_participants_in(
        &self,
        cx: &Ctx,
        request: MatchRequest,
    ) -> Result<Matches, Failure> {
        self.module_access(cx, Action::Write)?;
        let project = self.project(cx, true).await?;
        let (s, caller, req) = (self.clone(), cx.clone(), request.clone());
        let (matches, open) = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, req) = (s.clone(), caller.clone(), req.clone());
            Box::pin(async move { s.match_tx(tx, &cx, project, &req).await })
        })
        .await?;
        // After the commit: one Inbox item per open suggestion. A failure leaves the row open, so
        // a retried call raises it again.
        for domain in &open {
            self.raise_suggestion(cx, &request, domain).await;
        }
        Ok(matches)
    }

    async fn match_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        project: Uuid,
        req: &MatchRequest,
    ) -> Result<(Matches, Vec<String>), Failure> {
        let meeting = req.meeting_ref.as_str();
        let mut matches = Matches {
            persons: Vec::new(),
            companies: Vec::new(),
            primary_company: None,
            suggestions: Vec::new(),
        };
        if req.flags.private || req.flags.recruiting {
            self.decide(
                tx,
                cx,
                "meeting",
                meeting,
                meeting,
                None,
                MatchRule::NoMatch,
            )
            .await?;
            return Ok((matches, Vec::new()));
        }
        let over: Option<Option<String>> = sqlx::query_scalar(
            "SELECT target_ref FROM crm.match_override WHERE subject_kind = 'meeting' AND subject_key = $1",
        )
        .bind(meeting)
        .fetch_optional(&mut **tx)
        .await?;
        let forced = match over {
            Some(None) => {
                self.decide(
                    tx,
                    cx,
                    "meeting",
                    meeting,
                    meeting,
                    None,
                    MatchRule::Override,
                )
                .await?;
                return Ok((matches, Vec::new()));
            }
            Some(Some(target)) => match repo::parse_key(COMPANY, &target) {
                Some(Which::Number(n)) => {
                    match company_lookup(tx, cx.principal(), project, None, Some(n)).await? {
                        Lookup::Found(hit) => Some(hit),
                        _ => None,
                    }
                }
                _ => None,
            },
            None => None,
        };
        let mut seen: BTreeSet<String> = BTreeSet::new();
        let mut persons: Vec<(Uuid, EntityRef)> = Vec::new();
        let mut counts: Vec<(Hit, u32)> = Vec::new();
        let mut unknown: Vec<(String, String)> = Vec::new();
        for participant in &req.participants {
            let Ok(n) = normalize_email(&participant.email) else {
                continue;
            };
            if !seen.insert(n.email.clone()) {
                continue;
            }
            let Ok(domain) = normalize_domain(&n.domain) else {
                continue;
            };
            let who = Who {
                host: n.domain.clone(),
                domain: domain.clone(),
                email: Some(n.clone()),
            };
            let company = match &forced {
                Some(hit) => Resolved::found(hit.clone(), MatchRule::Override),
                None => self.company_for(tx, cx, project, &who).await?,
            };
            let rule = company.resolution.rule;
            let known = company.hit.is_some();
            let (resolution, person_id) = match rule {
                MatchRule::Internal
                | MatchRule::Ignored
                | MatchRule::Disposable
                | MatchRule::NoMatch => {
                    self.decide(tx, cx, "email", &n.email, meeting, None, rule)
                        .await?;
                    continue;
                }
                MatchRule::Override if !known => {
                    self.decide(tx, cx, "email", &n.email, meeting, None, rule)
                        .await?;
                    continue;
                }
                _ if known => {
                    self.person_core(
                        tx,
                        cx,
                        project,
                        &n,
                        participant.display_name.as_deref(),
                        CreatePolicy::IfCompanyKnown,
                        &company,
                        Origin::Meeting,
                    )
                    .await?
                }
                // Free-mail and unknown business domains: only a person already known by this
                // address is matched; nothing is created.
                _ => {
                    self.person_core(
                        tx,
                        cx,
                        project,
                        &n,
                        participant.display_name.as_deref(),
                        CreatePolicy::Never,
                        &company,
                        Origin::Meeting,
                    )
                    .await?
                }
            };
            if resolution.rule == MatchRule::Erased {
                self.decide(tx, cx, "email", &n.email, meeting, None, MatchRule::Erased)
                    .await?;
                continue;
            }
            let unknown_domain = rule == MatchRule::UnknownBusinessDomain;
            let result = if unknown_domain {
                Some(domain.as_str())
            } else {
                resolution.person.as_ref().map(|p| p.key.as_str())
            };
            let decided = if resolution.person.is_some() || known {
                resolution.rule
            } else {
                rule
            };
            self.decide(tx, cx, "email", &n.email, meeting, result, decided)
                .await?;
            if let (Some(id), Some(person)) = (person_id, resolution.person.clone()) {
                // This branch writes (the caller holds the CRM write permission): a matched
                // record the CRM has not adopted is adopted with the company of its address.
                self.adopt_directory_person(tx, cx, id, Origin::Meeting, false)
                    .await?;
                self.adopt_hit(tx, cx, &company, Origin::Meeting).await?;
                sqlx::query("UPDATE crm.person SET last_seen_at = $2 WHERE id = $1")
                    .bind(id)
                    .bind(cx.now())
                    .execute(&mut **tx)
                    .await?;
                if !persons.iter().any(|(have, _)| *have == id) {
                    persons.push((id, person));
                }
            }
            if let Some(hit) = company.hit {
                match counts.iter_mut().find(|(c, _)| c.id == hit.id) {
                    Some((_, n)) => *n += 1,
                    None => counts.push((hit, 1)),
                }
            } else if unknown_domain && !unknown.iter().any(|(d, _)| *d == domain) {
                unknown.push((domain.clone(), derive_name(&domain)));
            }
        }
        let mut companies = Vec::with_capacity(counts.len());
        for (hit, n) in counts {
            let open: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM crm.deal WHERE company_id = $1 AND status = 'open' AND deleted_at IS NULL)",
            )
            .bind(hit.id)
            .fetch_one(&mut **tx)
            .await?;
            companies.push((hit.number, hit.entity(), hit.relationship, n, open));
        }
        // Most external participants first; a tie goes to the company with an open deal, then to
        // the older company.
        companies.sort_by(|a, b| b.3.cmp(&a.3).then(b.4.cmp(&a.4)).then(a.0.cmp(&b.0)));
        matches.primary_company = companies.first().map(|c| c.1.clone());
        matches.companies = companies
            .into_iter()
            .map(
                |(_, company, relationship, participants, has_open_deal)| MatchedCompany {
                    company,
                    relationship,
                    participants,
                    has_open_deal,
                },
            )
            .collect();
        matches.persons = persons.into_iter().map(|(_, p)| p).collect();
        let mut open = Vec::new();
        for (domain, derived_name) in unknown {
            let state: String = sqlx::query_scalar(
                "INSERT INTO crm.company_suggestion (domain, derived_name, state, recipients, \
                 first_caller_ref, created_at) VALUES ($1,$2,'open',ARRAY[$3::uuid],$4,$5) \
                 ON CONFLICT (domain) DO UPDATE SET \
                   recipients = CASE WHEN $3::uuid = ANY(crm.company_suggestion.recipients) \
                       THEN crm.company_suggestion.recipients \
                       ELSE array_append(crm.company_suggestion.recipients, $3::uuid) END, \
                   state = CASE WHEN crm.company_suggestion.state = 'added' THEN 'open' \
                       ELSE crm.company_suggestion.state END, \
                   decided_at = CASE WHEN crm.company_suggestion.state = 'added' THEN NULL \
                       ELSE crm.company_suggestion.decided_at END \
                 RETURNING state",
            )
            .bind(&domain)
            .bind(&derived_name)
            .bind(req.owner_id.as_uuid())
            .bind(meeting)
            .bind(cx.now())
            .fetch_one(&mut **tx)
            .await?;
            if state == "open" {
                open.push(domain.clone());
                matches.suggestions.push(SuggestedDomain {
                    domain,
                    derived_name,
                });
            }
        }
        Ok((matches, open))
    }

    /// Sends the Inbox item for a suggested domain to the meeting owner. Best effort: the row
    /// stays open, so the next call raises it again.
    async fn raise_suggestion(&self, cx: &Ctx, req: &MatchRequest, domain: &str) {
        let Some(inbox) = self.deps.inbox.get() else {
            tracing::warn!("crm: the Inbox is not wired, the company suggestion waits");
            return;
        };
        let draft = InboxDraft {
            project_id: None,
            type_id: SUGGESTED.to_owned(),
            recipients: vec![req.owner_id],
            subject_ref: None,
            source_ref: Some(req.meeting_ref.clone()),
            title: format!("Add {domain} to the CRM?"),
            body_md: format!(
                "A meeting included people from {domain}, which the CRM does not know yet."
            ),
            due_at: None,
            group_vars: std::collections::BTreeMap::new(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("domain:{domain}")),
            test: false,
        };
        if inbox.raise(cx, draft).await.is_err() {
            tracing::warn!("crm: the company suggestion could not be raised yet");
        }
    }

    async fn resolve_suggestion_item(&self, cx: &Ctx, domain: &str) {
        if let Some(inbox) = self.deps.inbox.get()
            && inbox
                .resolve(cx, SUGGESTED, &format!("domain:{domain}"))
                .await
                .is_err()
        {
            tracing::warn!("crm: the company suggestion item could not be resolved");
        }
    }

    // ----------------------------------------------------------------- suggestions

    fn may_decide(cx: &Ctx, recipients: &[Uuid]) -> bool {
        cx.principal().role == Role::Admin || recipients.contains(&cx.principal().user_id.as_uuid())
    }

    pub(crate) async fn list_suggestions(&self, cx: &Ctx) -> Result<Vec<Suggestion>, Failure> {
        self.module_access(cx, Action::Read)?;
        let mut tx = self.begin(cx).await?;
        let rows = sqlx::query(
            "SELECT domain, derived_name, state, first_caller_ref, created_at \
             FROM crm.company_suggestion WHERE state = 'open' AND ($1 OR $2 = ANY(recipients)) \
             ORDER BY created_at, domain",
        )
        .bind(cx.principal().role == Role::Admin)
        .bind(cx.principal().user_id.as_uuid())
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        rows.iter()
            .map(|r| {
                Ok(Suggestion {
                    domain: r.try_get("domain")?,
                    derived_name: r.try_get("derived_name")?,
                    state: SuggestionState::parse(&r.try_get::<String, _>("state")?)
                        .ok_or_else(|| unavailable("state"))?,
                    first_caller_ref: r.try_get("first_caller_ref")?,
                    created_at: r.try_get("created_at")?,
                })
            })
            .collect::<Result<_, Failure>>()
    }

    /// Locks an open suggestion the caller may decide on; anything else is `NotFound`.
    async fn open_suggestion(
        tx: &mut Tx,
        cx: &Ctx,
        domain: &str,
    ) -> Result<(String, String), Failure> {
        let row = sqlx::query(
            "SELECT derived_name, state, recipients FROM crm.company_suggestion WHERE domain = $1 FOR UPDATE",
        )
        .bind(domain)
        .fetch_optional(&mut **tx)
        .await?
        .ok_or(CrmError::NotFound)?;
        let recipients: Vec<Uuid> = row.try_get("recipients")?;
        if !Self::may_decide(cx, &recipients) {
            return Err(CrmError::NotFound.into());
        }
        let state: String = row.try_get("state")?;
        if state != "open" {
            return Err(CrmError::NotFound.into());
        }
        Ok((domain.to_owned(), row.try_get("derived_name")?))
    }

    pub(crate) async fn add_suggestion_in(
        &self,
        cx: &Ctx,
        domain: &str,
        input: AddSuggestion,
    ) -> Result<Company, Failure> {
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let domain = normalize_domain(domain)
            .map_err(|_| invalid("/domain", "The value must be a registrable domain."))?;
        let name = input
            .name
            .as_deref()
            .map(companies::clean_name)
            .transpose()?;
        let project = self.project(cx, true).await?;
        let (s, caller) = (self.clone(), cx.clone());
        let company = in_tx(&self.deps.db, cx, {
            let (domain, name, input) = (domain.clone(), name.clone(), input.clone());
            move |tx| {
                let (s, cx, domain, name, input) = (
                    s.clone(),
                    caller.clone(),
                    domain.clone(),
                    name.clone(),
                    input.clone(),
                );
                Box::pin(async move {
                    let (domain, derived) = Self::open_suggestion(tx, &cx, &domain).await?;
                    let website = normalize_website(&domain).map_err(|_| {
                        invalid("/domain", "The value must be a registrable domain.")
                    })?;
                    let create = CreateCompany {
                        name: name.clone().unwrap_or(derived),
                        website: Some(domain.clone()),
                        origin: Some(Origin::Meeting),
                        deal: input.create_deal.then(NewCompanyDeal::default),
                        ..CreateCompany::default()
                    };
                    let company = s
                        .create_company_tx(
                            tx,
                            &cx,
                            &create,
                            create.name.clone(),
                            Some(website.website),
                            &[(domain.clone(), "website")],
                            None,
                            Origin::Meeting,
                            project,
                        )
                        .await?;
                    // The people met at this domain become contacts.
                    let emails: Vec<String> = sqlx::query_scalar(
                        "SELECT DISTINCT subject_key FROM crm.match_decision \
                         WHERE subject_kind = 'email' AND rule = 'unknown_business_domain' \
                         AND result_ref = $1 ORDER BY subject_key",
                    )
                    .bind(&domain)
                    .fetch_all(&mut **tx)
                    .await?;
                    for email in emails {
                        let Ok(n) = normalize_email(&email) else {
                            continue;
                        };
                        let who = Who {
                            host: n.domain.clone(),
                            domain: domain.clone(),
                            email: Some(n.clone()),
                        };
                        let resolved = s.company_for(tx, &cx, project, &who).await?;
                        s.person_core(
                            tx,
                            &cx,
                            project,
                            &n,
                            None,
                            CreatePolicy::IfCompanyKnown,
                            &resolved,
                            Origin::Meeting,
                        )
                        .await?;
                    }
                    sqlx::query(
                        "UPDATE crm.company_suggestion SET state = 'added', decided_at = $2, \
                         decided_by = $3, company_id = $4 WHERE domain = $1",
                    )
                    .bind(&domain)
                    .bind(cx.now())
                    .bind(cx.actor().user_id().as_uuid())
                    .bind(company.id.as_uuid())
                    .execute(&mut **tx)
                    .await?;
                    // The view returned above was built before the contacts existed.
                    let row = repo::read_company(
                        tx,
                        cx.principal(),
                        Which::Id(company.id.as_uuid()),
                        false,
                        false,
                    )
                    .await?;
                    view::company(tx, &s.currencies(), cx.principal(), &row).await
                })
            }
        })
        .await?;
        self.resolve_suggestion_item(cx, &domain).await;
        Ok(company)
    }

    pub(crate) async fn ignore_suggestion_in(&self, cx: &Ctx, domain: &str) -> Result<(), Failure> {
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let domain = normalize_domain(domain)
            .map_err(|_| invalid("/domain", "The value must be a registrable domain."))?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, {
            let domain = domain.clone();
            move |tx| {
                let (s, cx, domain) = (s.clone(), caller.clone(), domain.clone());
                Box::pin(async move {
                    Self::open_suggestion(tx, &cx, &domain).await?;
                    sqlx::query(
                        "INSERT INTO crm.domain_rule (pattern, kind, source, created_at, created_by) \
                         VALUES ($1,'ignored','suggestion',$2,$3) ON CONFLICT (pattern) DO NOTHING",
                    )
                    .bind(&domain)
                    .bind(cx.now())
                    .bind(cx.actor().user_id().as_uuid())
                    .execute(&mut **tx)
                    .await?;
                    rules::mirror_domain_rule(tx, s.dir(), &domain).await?;
                    sqlx::query(
                        "UPDATE crm.company_suggestion SET state = 'ignored', decided_at = $2, \
                         decided_by = $3 WHERE domain = $1",
                    )
                    .bind(&domain)
                    .bind(cx.now())
                    .bind(cx.actor().user_id().as_uuid())
                    .execute(&mut **tx)
                    .await?;
                    Ok(())
                })
            }
        })
        .await?;
        self.resolve_suggestion_item(cx, &domain).await;
        Ok(())
    }

    // ------------------------------------------------------------------- overrides

    pub(crate) async fn set_override_in(
        &self,
        cx: &Ctx,
        input: SetMatchOverride,
    ) -> Result<MatchOverride, Failure> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        let key = match input.subject_kind {
            SubjectKind::Email => {
                normalize_email(&input.subject_key)
                    .map_err(|_| invalid("/subject_key", "The value must be an email address."))?
                    .email
            }
            SubjectKind::Domain => normalize_domain(&input.subject_key)
                .map_err(|_| invalid("/subject_key", "The value must be a registrable domain."))?,
            SubjectKind::Meeting => {
                let ok = input
                    .subject_key
                    .parse::<wrapt_core::refs::HumanKey>()
                    .is_ok_and(|k| {
                        k.prefix().as_str() == "M" && k.to_string() == input.subject_key
                    });
                if !ok {
                    return Err(invalid(
                        "/subject_key",
                        "The value must be a meeting key such as M-41.",
                    )
                    .into());
                }
                input.subject_key.clone()
            }
        };
        let target = match &input.target {
            Some(t) => {
                let Some(Which::Number(n)) = repo::parse_key(COMPANY, t) else {
                    return Err(
                        invalid("/target", "The value must be a company key such as C-1.").into(),
                    );
                };
                Some(n)
            }
            None => None,
        };
        let project = self.project(cx, true).await?;
        let (s, caller) = (self.clone(), cx.clone());
        let input2 = input.clone();
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, input, key) = (s.clone(), caller.clone(), input2.clone(), key.clone());
            Box::pin(async move {
                // A target that was merged since is stored as its survivor (CC6 D5a).
                let mut stored_target = input.target.clone();
                if let Some(n) = target {
                    match company_lookup(tx, cx.principal(), project, None, Some(n)).await? {
                        Lookup::Found(hit) => stored_target = Some(hit.key()),
                        _ => {
                            return Err(invalid("/target", "The company does not exist.").into());
                        }
                    }
                }
                let kind = input.subject_kind.as_str();
                let row = sqlx::query(
                    "INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, \
                     created_by, created_at) VALUES ($1,$2,$3,$4,$5,$6) \
                     ON CONFLICT (subject_kind, subject_key) DO UPDATE SET \
                       target_ref = EXCLUDED.target_ref, created_by = EXCLUDED.created_by, \
                       created_at = EXCLUDED.created_at \
                     RETURNING id, created_at",
                )
                .bind(Uuid::now_v7())
                .bind(kind)
                .bind(&key)
                .bind(&stored_target)
                .bind(cx.actor().user_id().as_uuid())
                .bind(cx.now())
                .fetch_one(&mut **tx)
                .await?;
                rules::mirror_overrides(tx, s.dir(), &[row.try_get("id")?]).await?;
                let shown =
                    if input.subject_kind == SubjectKind::Email && !pii::can_see(cx.principal()) {
                        pii::mask_email(&key)
                    } else {
                        key
                    };
                Ok(MatchOverride {
                    id: row.try_get("id")?,
                    subject_kind: input.subject_kind,
                    subject_key: shown,
                    target: stored_target,
                    created_by: cx.actor().user_id(),
                    created_at: row.try_get::<Timestamp, _>("created_at")?,
                })
            })
        })
        .await
    }

    pub(crate) async fn remove_override_in(&self, cx: &Ctx, id: Uuid) -> Result<(), Failure> {
        self.module_access(cx, Action::Write)?;
        if is_agent(cx) {
            return Err(CrmError::Forbidden.into());
        }
        let mut tx = self.begin_write(cx).await?;
        let done = sqlx::query("DELETE FROM crm.match_override WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        if done.rows_affected() == 0 {
            return Err(CrmError::NotFound.into());
        }
        rules::forget_overrides(&mut tx, self.dir(), &[id]).await?;
        tx.commit().await?;
        Ok(())
    }
}
