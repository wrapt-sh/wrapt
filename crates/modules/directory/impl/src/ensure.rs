//! `ensure_person` (DR5b design D6): the CRM's `person_core` and `company_for` over the
//! Directory's own tables, so people are found or created under today's rules whatever the CRM's
//! state. It resolves through the same functions the Directory resolver uses
//! ([`organization_for_with`], [`person_for_with`]); only the readability predicate differs: the
//! writer has no principal, so a system actor reads everything and any other actor reads rows
//! with visibility `org` and the rows whose ACL names it.

use std::sync::Arc;

use serde_json::{Value, json};
use sqlx::types::Json;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::SystemClock;
use wrapt_core::{Actor, Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_directory_api::{
    AssertIdentifier, AssertOutcome, AssertRelation, AssertionMethod, BackfillRequest,
    CreationPolicy, DirectoryError, EnsureOrganization, EnsurePerson, Ensured, EnsuredOrganization,
    EnsuredPerson, EntityKind, ErasedProbe, IdentifierKind, OrganizationLink, OrganizationStatus,
    OrganizationUpsert, PersonStatus, PersonUpsert, RegisterEntity, RelationKind, ResolveRule,
    ResolvedRef, StandardColumns, Visibility,
};
use wrapt_graph::Graph;
use wrapt_identifiers::{normalize_domain, normalize_email};
use wrapt_plugin_sdk::directory::{CreatedRecord, CreationSource, ProvidesDirectory};

use crate::backfill::Met;
use crate::creation::{self, Records};
use crate::functions::{call_with, context};
use crate::legacy;
use crate::resolver::{
    PersonHit, ResolverConfig, Vis, Who, organization_for_with, person_for_with, who_of,
};
use crate::source_statements::{mark_of, marked, of_address};
use crate::writes::{
    Done, Fail, Who as Writer, assert_identifier, assert_relation, entity_json, register,
    upsert_organization, upsert_person,
};

/// The data class an address carries (the CRM mirror's fallback for an address).
const PII: &str = "crm.pii";

/// A name the caller gave, trimmed and capped; `None` when blank (the CRM's `is_free_text`).
fn free_text(name: Option<&str>) -> Option<String> {
    name.map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| n.chars().take(200).collect())
}

/// A readable name for a person met only by address: `jonas.example` becomes "Jonas Example"
/// (the CRM's `name_from_local`).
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

fn invalid(what: &str) -> Fail {
    Fail::Dir(DirectoryError::Invalid(what.to_owned()))
}

fn db(error: sqlx::Error) -> Fail {
    Fail::from(error)
}

/// The creation source an arrival comes from, and what it keeps with the address.
struct Arrival<'a> {
    source: &'a CreationSource,
    evidence: Value,
}

/// The class a source gives what it creates, as the graph and the rows take it.
fn class_of(source: &CreationSource) -> Done<DataClass> {
    source
        .data_class
        .parse()
        .map_err(|_| Fail::Dir(DirectoryError::Internal("source data class".to_owned())))
}

/// Marks the new record of `table` as made by the source.
async fn mark_row(
    c: &mut PgConnection,
    table: &str,
    id: Uuid,
    source: &CreationSource,
) -> Done<()> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE directory.{table} SET creation_source = $2 WHERE id = $1"
    )))
    .bind(id)
    .bind(&source.id)
    .execute(c)
    .await
    .map_err(db)?;
    Ok(())
}

/// The standard columns of a record `actor` creates now.
fn created_now(actor: &Actor, now: Timestamp, class: Option<DataClass>) -> Done<StandardColumns> {
    let via = serde_json::to_value(actor).map_err(|_| invalid("the actor"))?;
    let user = actor.user_id().as_uuid();
    Ok(StandardColumns {
        version: 1,
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: class.map(|c| c.as_str().to_owned()),
        created_at: now,
        updated_at: now,
        created_by: user,
        updated_by: user,
        created_via: via.clone(),
        updated_via: via,
        archived_at: None,
        deleted_at: None,
    })
}

async fn now(c: &mut PgConnection) -> Done<Timestamp> {
    sqlx::query_scalar("SELECT now()")
        .fetch_one(c)
        .await
        .map_err(db)
}

/// Pushes who the writer's reads show a row to: a system actor reads everything, any other one
/// the rows with visibility `org` and those whose ACL names it.
fn readable_by(
    actor: &Actor,
) -> impl Fn(&mut QueryBuilder<Postgres>, &str) -> Result<(), DirectoryError> + Sync + use<> {
    let user = actor.user_id().as_uuid();
    let all = matches!(actor, Actor::System { .. });
    move |q, alias| {
        if all {
            q.push("TRUE");
        } else {
            q.push(format!("({alias}.visibility = 'org' OR "));
            q.push_bind(user);
            q.push(format!(" = ANY({alias}.acl_principals))"));
        }
        Ok(())
    }
}

fn held_fail() -> Fail {
    Fail::Dir(DirectoryError::Refused(
        "the address belongs to another person".to_owned(),
    ))
}

/// The outcome of asserting the address: another owner is an error, so no caller commits a person
/// that does not hold its address.
fn held_elsewhere(outcome: AssertOutcome) -> Result<(), Fail> {
    match outcome {
        AssertOutcome::Added | AssertOutcome::Supported => Ok(()),
        AssertOutcome::Conflict { .. } => Err(held_fail()),
    }
}

/// Whether a person, whatever its state, already holds the address in the Directory or in the
/// legacy rows.
async fn address_held(c: &mut PgConnection, project: Uuid, email: &str) -> Done<bool> {
    let directory: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM directory.identifier WHERE project_id = $1 \
         AND kind = 'email' AND value_norm = $2 AND valid_to IS NULL)",
    )
    .bind(project)
    .bind(email)
    .fetch_one(&mut *c)
    .await
    .map_err(db)?;
    Ok(directory || legacy::email_held(c, project, email).await.map_err(db)?)
}

/// Whether an address is erased in any ledger the composition root configured: the ledgers the
/// resolver reads and the creation-only ones (every tombstone format applicable to an address,
/// ADR-0126 sections 8 and 10).
async fn erased(cfg: &ResolverConfig, probe: &ErasedProbe<'_>) -> Done<bool> {
    let cx = Ctx::system("directory.ensure_person", Arc::new(SystemClock));
    for ledger in cfg.erased.iter().chain(&cfg.creation_erased) {
        if ledger.is_erased(&cx, probe).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The person of the address for this arrival, and whether the record goes on as it is.
enum Known {
    /// An ordinary person, or for an arrival of a source also one a source made. The flag says
    /// that a source made it and that it becomes an ordinary one now.
    Person(PersonHit, bool),
    /// An ordinary person met by a source: nothing is added to it.
    Settled(PersonHit),
    Nobody,
}

/// Looks the address up. A person that only a source made is unknown to a rule that always
/// applies, unless that rule would create the person now: then it takes the record over.
async fn known(
    scope: &mut Tx,
    vis: Vis<'_>,
    (project, n): (Uuid, &wrapt_identifiers::NormalizedEmail),
    arrival: Option<&Arrival<'_>>,
    creates: bool,
) -> Done<Known> {
    let ordinary = person_for_with(scope, vis, project, n, Records::Ordinary).await?;
    if let Some(hit) = ordinary {
        return Ok(if arrival.is_some() {
            Known::Settled(hit)
        } else {
            Known::Person(hit, false)
        });
    }
    let Some(hit) = person_for_with(scope, vis, project, n, Records::All).await? else {
        return Ok(Known::Nobody);
    };
    if arrival.is_some() {
        return Ok(Known::Person(hit, false));
    }
    if !creates || !hit.readable {
        return Ok(Known::Nobody);
    }
    Ok(Known::Person(hit, true))
}

fn found(hit: &PersonHit) -> EnsuredPerson {
    EnsuredPerson {
        id: hit.person.id,
        number: hit.person.number,
        created: false,
    }
}

/// Whether the Directory takes the text as an address.
pub(crate) fn is_address(email: &str) -> bool {
    normalize_email(email).is_ok_and(|n| normalize_domain(&n.domain).is_ok())
}

/// Whether the Directory takes the text as a domain, or as an address at one.
pub(crate) fn is_domain(hint: &str) -> bool {
    who_of(hint, "").is_ok()
}

/// What two earlier records of one person or organization share.
pub(crate) fn key_of(request: &BackfillRequest) -> Option<(Uuid, String)> {
    match request {
        BackfillRequest::Person(p) => normalize_email(&p.email)
            .ok()
            .map(|n| (p.project, n.match_key)),
        BackfillRequest::Organization(o) => who_of(&o.hint, "").ok().map(|w| (o.project, w.domain)),
    }
}

/// What [`run`] and [`organization`] would meet for a source that is on, writing nothing: the
/// numbers an administrator sees before a back-fill.
pub(crate) async fn outlook(
    cfg: &ResolverConfig,
    c: &mut PgConnection,
    request: &BackfillRequest,
) -> Done<Met> {
    // The job is a system actor: it reads every row.
    let vis = |q: &mut QueryBuilder<Postgres>, _: &str| {
        q.push("TRUE");
        Ok(())
    };
    match request {
        BackfillRequest::Person(p) => {
            let Ok(n) = normalize_email(&p.email) else {
                return Ok(Met::Excluded);
            };
            let Ok(domain) = normalize_domain(&n.domain) else {
                return Ok(Met::Excluded);
            };
            let probe = ErasedProbe {
                email: &n.email,
                match_key: &n.match_key,
            };
            if erased(cfg, &probe).await? {
                return Ok(Met::Erased);
            }
            if p.organization == OrganizationLink::ByDomain {
                let asked = Who {
                    host: n.domain.clone(),
                    domain,
                    email: Some(n.clone()),
                };
                let found =
                    organization_for_with(c, cfg, &vis, p.project, &asked, Records::Ordinary)
                        .await?;
                if kept_out(found.resolution.rule) {
                    return Ok(Met::Excluded);
                }
            }
            let known = person_for_with(c, &vis, p.project, &n, Records::All)
                .await?
                .is_some()
                || address_held(c, p.project, &n.email).await?;
            Ok(if known { Met::Known } else { Met::Nobody })
        }
        BackfillRequest::Organization(o) => {
            let Ok(asked) = who_of(&o.hint, "") else {
                return Ok(Met::Excluded);
            };
            let found =
                organization_for_with(c, cfg, &vis, o.project, &asked, Records::All).await?;
            Ok(if found.found {
                Met::Known
            } else if found.resolution.rule != ResolveRule::UnknownBusinessDomain {
                Met::Excluded
            } else if domain_held(c, o.project, &asked.domain).await? {
                Met::Known
            } else {
                Met::Nobody
            })
        }
    }
}

/// The web intake's rule: nothing is matched, asserted or created for the workspace's own
/// domains, service domains and disposable providers.
const fn kept_out(rule: ResolveRule) -> bool {
    matches!(
        rule,
        ResolveRule::Internal | ResolveRule::Ignored | ResolveRule::Disposable
    )
}

/// What a source that is off answers for a person.
pub(crate) const NOBODY_OFF: Ensured = Ensured {
    person: None,
    organization: None,
    rule: ResolveRule::SourceOff,
};

/// What a source that is off answers for an organization.
pub(crate) const NOTHING_OFF: EnsuredOrganization = EnsuredOrganization {
    organization: None,
    created: false,
    rule: ResolveRule::SourceOff,
};

pub(crate) async fn run(
    graph: &Graph,
    cfg: &ResolverConfig,
    provides: &ProvidesDirectory,
    scope: &mut Tx,
    who: &Writer<'_>,
    req: &EnsurePerson,
) -> Done<Ensured> {
    // The switch comes first: an arrival of a source that is off leaves no trace.
    let arrival = match &req.policy {
        CreationPolicy::IfSourceEnabled {
            source,
            arrival,
            evidence,
        } => {
            let source = creation::declared(provides, source, CreatedRecord::Person)?;
            if !creation::takes(scope, source, *arrival).await? {
                return Ok(NOBODY_OFF);
            }
            Some(Arrival {
                source,
                evidence: marked(source, evidence)?,
            })
        }
        CreationPolicy::Never | CreationPolicy::IfOrgKnown | CreationPolicy::Always => None,
    };
    let class = arrival.as_ref().map(|a| class_of(a.source)).transpose()?;
    let evidence = arrival
        .as_ref()
        .map_or_else(|| json!({}), |a| a.evidence.clone());
    let n = normalize_email(&req.email).map_err(|_| invalid("the address is not an email"))?;
    let domain = normalize_domain(&n.domain).map_err(|_| invalid("the address is not an email"))?;
    // The erasure guard comes first: an erased address is never matched, asserted or created.
    let probe = ErasedProbe {
        email: &n.email,
        match_key: &n.match_key,
    };
    if erased(cfg, &probe).await? {
        return Ok(Ensured {
            person: None,
            organization: None,
            rule: ResolveRule::Erased,
        });
    }
    let actor = scope
        .actor()
        .cloned()
        .ok_or(Fail::Dir(DirectoryError::Unavailable))?;
    let vis = readable_by(&actor);
    let project = req.project;
    let (organization, rule, org_id) = match req.organization {
        OrganizationLink::ByDomain => {
            let resolve_who = Who {
                host: n.domain.clone(),
                domain,
                email: Some(n.clone()),
            };
            let resolved = {
                let c: &mut PgConnection = scope;
                organization_for_with(c, cfg, &vis, project, &resolve_who, Records::Ordinary)
                    .await
                    .map_err(Fail::Dir)?
            };
            let organization = resolved.resolution.organization.clone();
            let rule = resolved.resolution.rule;
            if kept_out(rule) {
                return Ok(Ensured {
                    person: None,
                    organization: None,
                    rule,
                });
            }
            let org_id = organization.as_ref().map(|o| o.id);
            (organization, rule, org_id)
        }
        // A meeting's override names the organization; no domain rule applies.
        OrganizationLink::Forced(org) => (None, ResolveRule::Override, Some(org)),
        // Campaigns' `ensure_person`: no organization, no domain rule.
        OrganizationLink::None => (None, ResolveRule::NoMatch, None),
    };

    let allowed = match req.policy {
        CreationPolicy::Never => false,
        CreationPolicy::IfOrgKnown => org_id.is_some(),
        CreationPolicy::Always | CreationPolicy::IfSourceEnabled { .. } => true,
    };
    let known = known(scope, &vis, (project, &n), arrival.as_ref(), allowed).await?;
    if let Known::Settled(hit) = &known {
        return Ok(Ensured {
            person: hit.readable.then(|| found(hit)),
            organization,
            rule: hit.rule,
        });
    }
    if let Known::Person(hit, taken_over) = known {
        if !hit.readable {
            return Ok(Ensured {
                person: None,
                organization,
                rule: hit.rule,
            });
        }
        let c: &mut PgConnection = scope;
        // A rule that only finds people repeats what a source of its plugin said: the statement
        // stays the source's and ends with what the source took it from.
        let evidence = if arrival.is_none() && !allowed {
            of_address(c, who, project, &hit.value)
                .await?
                .unwrap_or(evidence)
        } else {
            evidence
        };
        let mark = mark_of(&evidence);
        // The stored address that matched is the one the caller supports (a match by key adds no
        // second address), keeping its primary flag.
        let address = AssertIdentifier {
            project_id: project,
            entity_id: hit.person.id,
            kind: IdentifierKind::Email,
            value: hit.value.clone(),
            match_key: hit.match_key.clone(),
            is_primary: hit.primary,
            method: req.method,
            confidence: None,
            evidence,
            data_class: Some(class.map_or(PII, DataClass::as_str).to_owned()),
        };
        let employment = org_id.map(|org| works_at(project, hit.person.id, org, req, class, mark));
        // The stored address belongs to the person it matched; another owner can only appear when
        // a concurrent writer moved it, and the caller's transaction rolls back.
        if who.before {
            if taken_over {
                creation::take_over(graph, scope, who, hit.person.id).await?;
            }
            held_elsewhere(assert_identifier(scope, who, &address).await?)?;
            if let Some(works_at) = &employment {
                assert_relation(scope, who, works_at).await?;
            }
        } else {
            let context = context(scope, who.source, who.emit, true);
            let () = call_with!(
                scope,
                context,
                "SELECT directory_api_v1.support_record($1, $2, $3, $4)",
                Json(&address),
                employment.map(Json),
                taken_over
            )
            .map_err(Fail::Dir)?;
        }
        let c: &mut PgConnection = scope;
        repair_legacy(
            c,
            hit.person.id,
            org_id,
            &hit.value,
            hit.match_key.as_deref(),
            hit.primary,
        )
        .await?;
        return Ok(Ensured {
            person: Some(found(&hit)),
            organization,
            rule: hit.rule,
        });
    }

    // Nothing found: create when the policy allows. An organization is never created.
    if !allowed {
        let rule = if org_id.is_some() {
            ResolveRule::NoMatch
        } else {
            rule
        };
        return Ok(Ensured {
            person: None,
            organization,
            rule,
        });
    }
    // An address a person the resolver excludes still holds (a trashed one keeps its identifier
    // and its legacy row) is never given to a second person: the CRM refuses it as a conflict, so
    // nothing is created and the held person is not revived.
    if address_held(scope, project, &n.email).await? {
        return Ok(Ensured {
            person: None,
            organization,
            rule: ResolveRule::NoMatch,
        });
    }
    let name = free_text(req.display_name.as_deref()).unwrap_or_else(|| name_from_local(&n.email));
    let id = Uuid::now_v7();
    let entity = RegisterEntity {
        id,
        kind: EntityKind::Person,
        title: name.clone(),
        chip_state: Some(PersonStatus::Active.as_str().to_owned()),
        project_id: Some(project),
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: class,
    };
    let now = now(scope).await?;
    let standard = created_now(&actor, now, class)?;
    let (user, via) = (standard.created_by, standard.created_via.clone());
    let row = PersonUpsert {
        id,
        number: 0,
        project_id: project,
        standard,
        display_name: Some(name.clone()),
        status: PersonStatus::Active,
        merged_into: None,
    };
    let mark = mark_of(&evidence);
    let address = AssertIdentifier {
        project_id: project,
        entity_id: id,
        kind: IdentifierKind::Email,
        value: n.email.clone(),
        match_key: Some(n.match_key.clone()),
        is_primary: true,
        method: req.method,
        confidence: None,
        evidence,
        data_class: Some(class.map_or(PII, DataClass::as_str).to_owned()),
    };
    let employment = org_id.map(|org| works_at(project, id, org, req, class, mark));
    // A person is never committed without its address (a race with a writer that took it since
    // the check above): the error rolls the caller's transaction back.
    let number = if who.before {
        let number = register(graph, scope, &entity).await?.key.number();
        let number = i64::try_from(number).map_err(|_| invalid("the key number"))?;
        upsert_person(scope, who, &PersonUpsert { number, ..row }).await?;
        if let Some(arrival) = &arrival {
            mark_row(scope, "person", id, arrival.source).await?;
        }
        held_elsewhere(assert_identifier(scope, who, &address).await?)?;
        if let Some(works_at) = &employment {
            assert_relation(scope, who, works_at).await?;
        }
        number
    } else {
        create(
            scope,
            who,
            &json!({"entity": entity_json(&entity), "row": row, "source": arrival.map(|a| &a.source.id),
                "identifier": address, "relation": employment}),
        )
        .await?
    };
    let c: &mut PgConnection = scope;
    legacy::write_person(
        c,
        &legacy::LegacyBase {
            id,
            number,
            project,
            name: &name,
            actor: user,
            via: &via,
            at: now,
        },
    )
    .await
    .map_err(db)?;
    let wrote = legacy::write_email(c, id, project, &n.email, &n.match_key, true, now)
        .await
        .map_err(db)?;
    if !wrote {
        return Err(held_fail());
    }
    if let Some(org) = org_id {
        legacy::write_affiliation(c, id, org, now)
            .await
            .map_err(db)?;
    }
    Ok(Ensured {
        person: Some(EnsuredPerson {
            id,
            number,
            created: true,
        }),
        organization,
        rule,
    })
}

/// Creates `record` (`directory_api_v1.create_record`) and returns the number of its key.
async fn create(tx: &mut Tx, who: &Writer<'_>, record: &Value) -> Done<i64> {
    let context = context(tx, who.source, who.emit, true);
    call_with!(
        tx,
        context,
        "SELECT directory_api_v1.create_record($1, $2)",
        record
    )
    .map_err(Fail::Dir)
}

/// Whether an organization, whatever its state, already holds the domain in the Directory or in
/// the legacy rows.
async fn domain_held(c: &mut PgConnection, project: Uuid, domain: &str) -> Done<bool> {
    let directory: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM directory.identifier WHERE project_id = $1 \
         AND kind = 'domain' AND value_norm = $2 AND valid_to IS NULL)",
    )
    .bind(project)
    .bind(domain)
    .fetch_one(&mut *c)
    .await
    .map_err(db)?;
    Ok(directory || legacy::domain_held(c, project, domain).await.map_err(db)?)
}

/// `ensure_organization`: the organization of a business domain, created by a source that is on.
pub(crate) async fn organization(
    graph: &Graph,
    cfg: &ResolverConfig,
    provides: &ProvidesDirectory,
    scope: &mut Tx,
    who: &Writer<'_>,
    req: &EnsureOrganization,
) -> Done<EnsuredOrganization> {
    let answer = |organization, created, rule| EnsuredOrganization {
        organization,
        created,
        rule,
    };
    let source = creation::declared(provides, &req.source, CreatedRecord::Organization)?;
    if !creation::takes(scope, source, req.arrival).await? {
        return Ok(NOTHING_OFF);
    }
    let class = class_of(source)?;
    let asked = who_of(&req.hint, "the hint is no domain or address")?;
    let (project, domain) = (req.project, asked.domain.clone());
    // Two arrivals of one domain at the same time are one organization: the second one waits
    // and then finds what the first one created.
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("directory.domain:{project}:{domain}"))
        .execute(&mut **scope)
        .await
        .map_err(db)?;
    let actor = scope
        .actor()
        .cloned()
        .ok_or(Fail::Dir(DirectoryError::Unavailable))?;
    let resolved = organization_for_with(
        scope,
        cfg,
        &readable_by(&actor),
        project,
        &asked,
        Records::All,
    )
    .await?;
    if resolved.found || resolved.resolution.rule != ResolveRule::UnknownBusinessDomain {
        return Ok(answer(
            resolved.resolution.organization,
            false,
            resolved.resolution.rule,
        ));
    }
    // A trashed organization keeps its domain: it is neither revived nor made a second time.
    if domain_held(scope, project, &domain).await? {
        return Ok(answer(None, false, ResolveRule::NoMatch));
    }
    let name = free_text(Some(&req.name)).unwrap_or_else(|| domain.clone());
    let id = Uuid::now_v7();
    let status = OrganizationStatus::Active;
    let entity = RegisterEntity {
        id,
        kind: EntityKind::Organization,
        title: name.clone(),
        chip_state: Some(status.as_str().to_owned()),
        project_id: Some(project),
        visibility: Visibility::Org,
        acl_principals: Vec::new(),
        data_class: Some(class),
    };
    let now = now(scope).await?;
    let standard = created_now(&actor, now, Some(class))?;
    let (user, via) = (standard.created_by, standard.created_via.clone());
    let row = OrganizationUpsert {
        id,
        number: 0,
        project_id: project,
        standard,
        name: name.clone(),
        website: None,
        status,
        merged_into: None,
    };
    let held = AssertIdentifier {
        project_id: project,
        entity_id: id,
        kind: IdentifierKind::Domain,
        value: domain.clone(),
        match_key: None,
        is_primary: true,
        method: AssertionMethod::DomainExact,
        confidence: None,
        evidence: req.evidence.clone(),
        data_class: Some(class.as_str().to_owned()),
    };
    let number = if who.before {
        let number = register(graph, scope, &entity).await?.key.number();
        let number = i64::try_from(number).map_err(|_| invalid("the key number"))?;
        upsert_organization(scope, who, &OrganizationUpsert { number, ..row }).await?;
        mark_row(scope, "organization", id, source).await?;
        held_elsewhere(assert_identifier(scope, who, &held).await?)?;
        number
    } else {
        create(
            scope,
            who,
            &json!({"entity": entity_json(&entity), "row": row, "source": source.id, "identifier": held}),
        )
        .await?
    };
    legacy::write_company(
        scope,
        &legacy::LegacyBase {
            id,
            number,
            project,
            name: &name,
            actor: user,
            via: &via,
            at: now,
        },
        &domain,
    )
    .await
    .map_err(db)?;
    Ok(answer(
        Some(ResolvedRef { id, number, name }),
        true,
        ResolveRule::DomainExact,
    ))
}

fn works_at(
    project: Uuid,
    person: Uuid,
    org: Uuid,
    req: &EnsurePerson,
    class: Option<DataClass>,
    evidence: Value,
) -> AssertRelation {
    AssertRelation {
        project_id: project,
        kind: RelationKind::WorksAt,
        from_id: person,
        to_id: org,
        method: req.method,
        confidence: None,
        evidence,
        data_class: class.map(|c| c.as_str().to_owned()),
        valid_from: None,
    }
}

/// Keeps the legacy rows of an existing person complete when the CRM has not adopted it: writes
/// the base rows a Directory-only person lacks and the affiliation of a newly known organization.
/// A person with a regular origin is the CRM's own and is left alone.
async fn repair_legacy(
    c: &mut PgConnection,
    person: Uuid,
    org: Option<Uuid>,
    email: &str,
    match_key: Option<&str>,
    primary: bool,
) -> Done<()> {
    let origin = legacy::person_origin(c, person).await.map_err(db)?;
    if origin.as_deref().is_some_and(|o| o != legacy::UNADOPTED) {
        return Ok(());
    }
    let row: Option<(
        i64,
        Uuid,
        Option<String>,
        Uuid,
        serde_json::Value,
        Timestamp,
    )> = sqlx::query_as(
        "SELECT number, project_id, display_name, created_by, created_via, created_at \
             FROM directory.person WHERE id = $1",
    )
    .bind(person)
    .fetch_optional(&mut *c)
    .await
    .map_err(db)?;
    let Some((number, project, name, by, via, at)) = row else {
        return Ok(());
    };
    if origin.is_none() {
        legacy::write_person(
            c,
            &legacy::LegacyBase {
                id: person,
                number,
                project,
                name: name.as_deref().unwrap_or_default(),
                actor: by,
                via: &via,
                at,
            },
        )
        .await
        .map_err(db)?;
    }
    let key = match_key.unwrap_or(email);
    legacy::write_email(c, person, project, email, key, primary, at)
        .await
        .map_err(db)?;
    if let Some(org) = org {
        legacy::write_affiliation(c, person, org, at)
            .await
            .map_err(db)?;
    }
    Ok(())
}
