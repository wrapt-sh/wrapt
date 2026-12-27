//! `ensure_person` (DR5b design D6): the CRM's `person_core` and `company_for` over the
//! Directory's own tables, so people are found or created under today's rules whatever the CRM's
//! state. It resolves through the same functions the Directory resolver uses
//! ([`organization_for_with`], [`person_for_with`]); only the readability predicate differs: the
//! writer has no principal, so a system actor reads everything and any other actor reads rows
//! with visibility `org` and the rows whose ACL names it.

use std::sync::Arc;

use serde_json::json;
use sqlx::{PgConnection, Postgres, QueryBuilder};
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_core::{Actor, Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_directory_api::{
    AssertIdentifier, AssertOutcome, AssertRelation, CreationPolicy, DirectoryError, EnsurePerson,
    Ensured, EnsuredPerson, EntityKind, ErasedProbe, IdentifierKind, OrganizationLink,
    PersonStatus, PersonUpsert, RegisterEntity, RelationKind, ResolveRule, StandardColumns,
    Visibility,
};
use wrapt_identifiers::{normalize_domain, normalize_email};

use crate::legacy;
use crate::resolver::{ResolverConfig, Who, organization_for_with, person_for_with};
use crate::writes::{
    Done, Fail, Who as Writer, assert_identifier, assert_relation, register, upsert_person,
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
async fn address_held(scope: &mut Tx, project: Uuid, email: &str) -> Done<bool> {
    let c: &mut PgConnection = scope;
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

pub(crate) async fn run(
    graph: &wrapt_graph::Graph,
    cfg: &ResolverConfig,
    scope: &mut Tx,
    who: &Writer<'_>,
    req: &EnsurePerson,
) -> Done<Ensured> {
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
    let user = actor.user_id().as_uuid();
    let all = matches!(actor, Actor::System { .. });
    let vis = move |q: &mut QueryBuilder<Postgres>, alias: &str| -> Result<(), DirectoryError> {
        if all {
            q.push("TRUE");
        } else {
            q.push(format!("({alias}.visibility = 'org' OR "));
            q.push_bind(user);
            q.push(format!(" = ANY({alias}.acl_principals))"));
        }
        Ok(())
    };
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
                organization_for_with(c, cfg, &vis, project, &resolve_who)
                    .await
                    .map_err(Fail::Dir)?
            };
            let organization = resolved.resolution.organization.clone();
            let rule = resolved.resolution.rule;
            // The web intake's rule: nothing is matched, asserted or created for the workspace's
            // own domains, service domains and disposable providers.
            if matches!(
                rule,
                ResolveRule::Internal | ResolveRule::Ignored | ResolveRule::Disposable
            ) {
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

    let hit = {
        let c: &mut PgConnection = scope;
        person_for_with(c, &vis, project, &n)
            .await
            .map_err(Fail::Dir)?
    };
    if let Some(hit) = hit {
        if !hit.readable {
            return Ok(Ensured {
                person: None,
                organization,
                rule: hit.rule,
            });
        }
        let c: &mut PgConnection = scope;
        // The stored address that matched is the one the caller supports (a match by key adds no
        // second address), keeping its primary flag.
        let outcome = assert_identifier(
            c,
            who,
            &AssertIdentifier {
                project_id: project,
                entity_id: hit.person.id,
                kind: IdentifierKind::Email,
                value: hit.value.clone(),
                match_key: hit.match_key.clone(),
                is_primary: hit.primary,
                method: req.method,
                confidence: None,
                evidence: json!({}),
                data_class: Some(PII.to_owned()),
            },
        )
        .await?;
        // The stored address belongs to the person it matched; another owner can only appear when
        // a concurrent writer moved it, and the caller's transaction rolls back.
        held_elsewhere(outcome)?;
        if let Some(org) = org_id {
            assert_relation(c, who, &works_at(project, hit.person.id, org, req)).await?;
        }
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
            person: Some(EnsuredPerson {
                id: hit.person.id,
                number: hit.person.number,
                created: false,
            }),
            organization,
            rule: hit.rule,
        });
    }

    // Nothing found: create when the policy allows. An organization is never created.
    let allowed = match req.policy {
        CreationPolicy::Never => false,
        CreationPolicy::IfOrgKnown => org_id.is_some(),
        CreationPolicy::Always => true,
    };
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
    let key = register(
        graph,
        scope,
        &RegisterEntity {
            id,
            kind: EntityKind::Person,
            title: name.clone(),
            chip_state: Some(PersonStatus::Active.as_str().to_owned()),
            project_id: Some(project),
            visibility: Visibility::Org,
            acl_principals: Vec::new(),
            data_class: None,
        },
    )
    .await?
    .key;
    let number = i64::try_from(key.number()).map_err(|_| invalid("the key number"))?;
    let c: &mut PgConnection = scope;
    let now: Timestamp = sqlx::query_scalar("SELECT now()")
        .fetch_one(&mut *c)
        .await
        .map_err(db)?;
    let via = serde_json::to_value(&actor).map_err(|_| invalid("the actor"))?;
    upsert_person(
        c,
        who,
        &PersonUpsert {
            id,
            number,
            project_id: project,
            standard: StandardColumns {
                version: 1,
                visibility: Visibility::Org,
                acl_principals: Vec::new(),
                data_class: None,
                created_at: now,
                updated_at: now,
                created_by: user,
                updated_by: user,
                created_via: via.clone(),
                updated_via: via.clone(),
                archived_at: None,
                deleted_at: None,
            },
            display_name: Some(name.clone()),
            status: PersonStatus::Active,
            merged_into: None,
        },
    )
    .await?;
    let outcome = assert_identifier(
        c,
        who,
        &AssertIdentifier {
            project_id: project,
            entity_id: id,
            kind: IdentifierKind::Email,
            value: n.email.clone(),
            match_key: Some(n.match_key.clone()),
            is_primary: true,
            method: req.method,
            confidence: None,
            evidence: json!({}),
            data_class: Some(PII.to_owned()),
        },
    )
    .await?;
    // A person is never committed without its address (a race with a writer that took it since
    // the check above): the error rolls the caller's transaction back.
    held_elsewhere(outcome)?;
    if let Some(org) = org_id {
        assert_relation(c, who, &works_at(project, id, org, req)).await?;
    }
    legacy::write_person(
        c,
        &legacy::LegacyPerson {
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

fn works_at(project: Uuid, person: Uuid, org: Uuid, req: &EnsurePerson) -> AssertRelation {
    AssertRelation {
        project_id: project,
        kind: RelationKind::WorksAt,
        from_id: person,
        to_id: org,
        method: req.method,
        confidence: None,
        evidence: json!({}),
        data_class: None,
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
            &legacy::LegacyPerson {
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
