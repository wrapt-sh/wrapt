//! Companies and their domains (CC4 D4): create with an optional deal, merge-patch, hidden and
//! active, soft delete and restore, domain add and remove. Every write locks with the visibility
//! predicate first, mirrors the graph row in its transaction and records provenance.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, Version, id::UserId, principal::Principal, refs::Prefix};
use wrapt_crm_api::{
    AddDomain, COMPANY, Company, CompanyCreatedV1, CompanyDeletedV1, CompanyDomainAddedV1,
    CompanyDomainRemovedV1, CompanyHiddenV1, CompanyPatch, CompanyRestoredV1, CompanyStatus,
    CompanyUpdatedV1, CreateCompany, CrmError, DealDeletedV1, DealRestoredV1, DealUpdatedV1,
    FieldChange, FieldEntity, Origin, Relationship,
};
use wrapt_db::{DbError, Tx};
use wrapt_directory_api::{ClaimRecord, EntityKind, RegisterEntity, Visibility};
use wrapt_graph::{EntityMetaPatch, EntityState};
use wrapt_identity::UserStatus;

use super::{
    Failure, Service, acl_snapshot, agent_create, custom, diff, in_tx, invalid, is_agent,
    is_domain_conflict, next_version, pricing, provenance, require_row, unavailable, view,
};
use crate::directory::mirror;
use crate::{
    matching::normalize::{normalize_domain, normalize_website},
    repo::{self, CompanyRow, DealRow, Which},
};

const MAX_TEXT: usize = 500;
const TRASH_DAYS: i64 = 30;

/// `Company` -> the facets every company event carries (status, owner, relationship).
pub(crate) fn facets(row: &CompanyRow) -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("status".into(), json!(row.status));
    m.insert("owner_id".into(), json!(row.owner_id));
    m.insert("relationship".into(), json!(row.relationship));
    m
}

pub(crate) fn clean_name(name: &str) -> Result<String, CrmError> {
    let name = name.trim();
    let length = name.chars().count();
    if length == 0 || length > 200 {
        return Err(invalid(
            "/name",
            "The name must contain 1 to 200 characters.",
        ));
    }
    Ok(name.to_owned())
}

pub(crate) fn clean_text(pointer: &str, text: &str) -> Result<String, CrmError> {
    let text = text.trim();
    if text.chars().count() > MAX_TEXT {
        return Err(invalid(pointer, "The text must be at most 500 characters."));
    }
    Ok(text.to_owned())
}

/// A checked company patch: the cleaned name, website and source.
pub(crate) type CompanyPrep = (
    Option<String>,
    Option<Option<crate::matching::normalize::NormalizedWebsite>>,
    Option<Option<String>>,
);

/// A checked company creation: the cleaned name, website, domains and source.
pub(crate) type CreatePrep = (
    String,
    Option<crate::matching::normalize::NormalizedWebsite>,
    Vec<(String, &'static str)>,
    Option<String>,
);

pub(crate) fn origin_of(cx: &Ctx, requested: Option<Origin>) -> Origin {
    requested.unwrap_or_else(|| origin_of_actor(cx.actor()))
}

/// The origin a creation by `actor` gets when the path names none: a loop run's, else manual.
pub(crate) fn origin_of_actor(actor: &wrapt_core::Actor) -> Origin {
    match actor {
        wrapt_core::Actor::Agent { agent, .. }
            if agent.kind == wrapt_core::actor::AgentKind::LoopRun =>
        {
            Origin::Loop
        }
        _ => Origin::Manual,
    }
}

fn domain_names(domains: &[(String, &'static str)]) -> Vec<String> {
    let mut out = Vec::with_capacity(domains.len());
    for (d, _) in domains {
        out.push(d.clone());
    }
    out
}

fn domain_error(pointer: &str) -> CrmError {
    invalid(
        pointer,
        "The domain must be a registrable domain such as example.com.",
    )
}

impl Service {
    /// An owner must be an active, non-system user.
    pub(crate) async fn check_owner(
        &self,
        owner: Option<Uuid>,
        pointer: &str,
    ) -> Result<(), CrmError> {
        let Some(owner) = owner else { return Ok(()) };
        let user = self
            .deps
            .identity
            .user(UserId::from_uuid(owner))
            .await
            .map_err(unavailable)?
            .filter(|u| u.status == UserStatus::Active && !u.is_system);
        if user.is_none() {
            return Err(invalid(
                pointer,
                "The owner must be an active, non-system user.",
            ));
        }
        Ok(())
    }

    pub(crate) async fn get_company(&self, cx: &Ctx, key: &str) -> Result<Company, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let mut row = repo::read_company_any(&mut tx, cx.principal(), which, false, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        // A merged key answers with the survivor and the key that was asked for (CC6 D9).
        let asked = (row.status == "merged").then(|| row.key());
        if asked.is_some() {
            let survivor = repo::merged_into(&mut tx, "company", row.id)
                .await?
                .ok_or(CrmError::NotFound)?;
            row = repo::read_company(&mut tx, cx.principal(), Which::Id(survivor), false, false)
                .await?;
            require_row(cx, Action::Read, &row.guard())?;
        }
        let mut company = view::company(&mut tx, &self.currencies(), cx.principal(), &row).await?;
        company.redirected_from = asked;
        Ok(company)
    }

    /// Checks a company creation before any row is touched: module access, the cleaned name,
    /// website and source, the domains in priority order, and the owners.
    pub(crate) async fn prep_company_create(
        &self,
        cx: &Ctx,
        input: &CreateCompany,
    ) -> Result<CreatePrep, Failure> {
        self.module_access(cx, Action::Write)?;
        let name = clean_name(&input.name)?;
        let website = input
            .website
            .as_deref()
            .map(|w| {
                normalize_website(w).map_err(|_| {
                    invalid(
                        "/website",
                        "The website must start with http:// or https://, or be a bare domain.",
                    )
                })
            })
            .transpose()?;
        // The website's domain comes first and is the primary domain.
        let mut domains: Vec<(String, &'static str)> = Vec::new();
        if let Some(w) = &website {
            domains.push((w.domain.clone(), "website"));
        }
        for (i, d) in input.domains.iter().enumerate() {
            let d = normalize_domain(d).map_err(|_| domain_error(&format!("/domains/{i}")))?;
            if !domains.iter().any(|(have, _)| *have == d) {
                domains.push((d, "manual"));
            }
        }
        self.check_owner(input.owner_id.as_ref().map(UserId::as_uuid), "/owner_id")
            .await?;
        if let Some(deal) = &input.deal {
            self.check_owner(
                deal.owner_id.as_ref().map(UserId::as_uuid),
                "/deal/owner_id",
            )
            .await?;
        }
        let source = input
            .source
            .as_deref()
            .map(|s| clean_text("/source", s))
            .transpose()?;
        Ok((name, website, domains, source))
    }

    pub(crate) async fn create_company_in(
        &self,
        cx: &Ctx,
        input: CreateCompany,
    ) -> Result<Company, Failure> {
        self.module_access(cx, Action::Write)?;
        agent_create(cx)?;
        let (name, website, domains, source) = self.prep_company_create(cx, &input).await?;
        let origin = origin_of(cx, input.origin);
        let project = self
            .for_create(input.project.as_deref())
            .project(cx, true)
            .await?;
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, {
            let (name, website, domains, source, input) = (
                name.clone(),
                website.clone(),
                domains.clone(),
                source.clone(),
                input.clone(),
            );
            move |tx| {
                let (s, cx, name, website, domains, source, input) = (
                    s.clone(),
                    caller.clone(),
                    name.clone(),
                    website.clone(),
                    domains.clone(),
                    source.clone(),
                    input.clone(),
                );
                Box::pin(async move {
                    let company = s
                        .create_company_tx(
                            tx,
                            &cx,
                            &input,
                            name,
                            website.map(|w| w.website),
                            &domains,
                            source,
                            origin,
                            project,
                        )
                        .await?;
                    super::replay::enlisted(tx, &cx, &company).await?;
                    Ok(company)
                })
            }
        })
        .await;
        match outcome {
            Err(Failure::Db(DbError::Conflict {
                constraint: Some(ref name),
                ..
            })) if is_domain_conflict(name) => {
                // A concurrent writer took a domain between the check and the insert.
                let mut tx = self.begin(cx).await?;
                let existing = self
                    .first_held(
                        &mut tx,
                        cx.principal(),
                        project,
                        domain_names(&domains).iter().map(String::as_str),
                    )
                    .await?
                    .flatten();
                Err(CrmError::Conflict { existing }.into())
            }
            other => other,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn create_company_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateCompany,
        name: String,
        website: Option<String>,
        domains: &[(String, &'static str)],
        source: Option<String>,
        origin: Origin,
        project: Uuid,
    ) -> Result<Company, Failure> {
        self.writable(cx, Some(project)).await?;
        // A company that only a creation source made becomes this one: it keeps its key.
        let claimed = self
            .dir()
            .claim_source_made(
                tx,
                &ClaimRecord {
                    project,
                    kind: EntityKind::Organization,
                    title: name.clone(),
                    values: domain_names(domains),
                    match_keys: Vec::new(),
                },
            )
            .await?;
        if let Some(existing) = self
            .first_held(
                tx,
                cx.principal(),
                project,
                domain_names(domains).iter().map(String::as_str),
            )
            .await?
        {
            return Err(CrmError::Conflict { existing }.into());
        }
        // Shared with a seed pack's pristine-only field replacement, which holds it exclusively
        // while it checks for companies and renames: the custom values below are validated
        // against definitions that stay as they are until this transaction ends.
        sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended($1, 0))")
            .bind(format!("crm.company_create:{project}"))
            .execute(&mut **tx)
            .await?;
        let custom = custom::validate_new(tx, FieldEntity::Company, project, &input.custom).await?;
        let id = claimed.map_or_else(Uuid::now_v7, |c| c.id);
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let mut row = CompanyRow {
            id,
            number: claimed.map_or(0, |c| c.number),
            version: Version::INITIAL,
            visibility: "org".into(),
            acl_principals: Vec::new(),
            data_class: None,
            created_at: cx.now(),
            updated_at: cx.now(),
            created_by: cx.actor().user_id().as_uuid(),
            updated_by: cx.actor().user_id().as_uuid(),
            created_via: actor.clone(),
            updated_via: actor,
            deleted_at: None,
            name,
            status: CompanyStatus::Active.as_str().into(),
            owner_id: input.owner_id.as_ref().map(UserId::as_uuid),
            website,
            source,
            origin: origin.as_str().into(),
            relationship: input.relationship.map(|r| r.as_str().to_owned()),
            custom: Value::Object(custom),
            project_id: Some(project),
        };
        // The Directory owns the `C` prefix (DR5b): it draws the number and writes the graph row
        // with module `directory`, in this transaction.
        if claimed.is_none() {
            let key = self
                .dir()
                .register_entity(
                    tx,
                    &RegisterEntity {
                        id,
                        kind: EntityKind::Organization,
                        title: row.name.clone(),
                        chip_state: Some(row.status.clone()),
                        project_id: Some(project),
                        visibility: Visibility::Org,
                        acl_principals: Vec::new(),
                        data_class: None,
                    },
                )
                .await?
                .key;
            row.number = i64::try_from(key.number()).map_err(unavailable)?;
        }
        repo::insert_company(tx, &row).await?;
        for (i, (domain, source)) in domains.iter().enumerate() {
            sqlx::query(
                "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
                 VALUES ($1,$2,$3,$4,$5,$6)",
            )
            .bind(domain)
            .bind(id)
            .bind(i == 0)
            .bind(source)
            .bind(cx.now())
            .bind(project)
            .execute(&mut **tx)
            .await?;
        }
        mirror::mirror_company(tx, self.dir(), id).await?;
        let mut keys: Vec<String> = vec!["name".into()];
        for (present, key) in [
            (row.website.is_some(), "website"),
            (row.owner_id.is_some(), "owner_id"),
            (row.source.is_some(), "source"),
            (row.relationship.is_some(), "relationship"),
        ] {
            if present {
                keys.push(key.into());
            }
        }
        keys.extend(
            row.custom
                .as_object()
                .into_iter()
                .flatten()
                .map(|(k, _)| format!("custom.{k}")),
        );
        provenance::record(
            tx,
            cx,
            id,
            keys.iter().map(String::as_str),
            &self.source(cx),
        )
        .await?;
        let payload = CompanyCreatedV1 {
            number: row.number,
            name: row.name.clone(),
            status: CompanyStatus::Active,
            owner_id: row.owner_id,
            website: row.website.clone(),
            source: row.source.clone(),
            origin,
            relationship: input.relationship,
            domains: domains.iter().map(|(d, _)| d.clone()).collect(),
            custom: row
                .custom
                .as_object()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .collect(),
        };
        self.emit(
            tx,
            "crm.company.created",
            &row.key(),
            id,
            row.version,
            &payload,
            acl_snapshot(&row.guard())?,
            facets(&row),
        )
        .await?;
        if let Some(deal) = &input.deal {
            self.create_deal_for(
                tx,
                cx,
                &row,
                None,
                deal.stage.as_deref(),
                deal.owner_id.as_ref().map(UserId::as_uuid),
                None,
                Map::new(),
            )
            .await?;
        }
        view::company(tx, &self.currencies(), cx.principal(), &row).await
    }

    /// The key of the first of `domains` that another company holds. `Some(None)` is a holder the
    /// caller may not know of (trashed or unreadable); `None` means all are free.
    pub(crate) async fn first_held<'a>(
        &self,
        tx: &mut Tx,
        p: &Principal,
        project: Uuid,
        domains: impl IntoIterator<Item = &'a str>,
    ) -> Result<Option<Option<String>>, Failure> {
        for domain in domains {
            if let Some(holder) = domain_holder(tx, p, project, domain).await? {
                return Ok(Some(holder.readable_key));
            }
        }
        Ok(None)
    }

    /// [`first_held`](Self::first_held) for a creation: a company that only a creation source made
    /// is no obstacle, the creation takes it over.
    pub(crate) async fn first_held_by_another<'a>(
        &self,
        tx: &mut Tx,
        p: &Principal,
        project: Uuid,
        domains: impl IntoIterator<Item = &'a str>,
    ) -> Result<Option<Option<String>>, Failure> {
        for domain in domains {
            if let Some(holder) = domain_holder(tx, p, project, domain).await?
                && self.source_made(tx, &[holder.id]).await?.is_empty()
            {
                return Ok(Some(holder.readable_key));
            }
        }
        Ok(None)
    }

    pub(crate) async fn update_company_in(
        &self,
        cx: &Ctx,
        key: &str,
        patch: CompanyPatch,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let (name, website, source) = self.prep_company_patch(&patch).await?;
        let domains: Vec<String> = website.iter().flatten().map(|w| w.domain.clone()).collect();
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, patch, name, website, source) = (
                s.clone(),
                caller.clone(),
                patch.clone(),
                name.clone(),
                website.clone(),
                source.clone(),
            );
            Box::pin(async move {
                let company = s
                    .update_company_tx(tx, &cx, which, patch, name, website, source, expected)
                    .await?;
                super::replay::enlisted(tx, &cx, &company).await?;
                Ok(company)
            })
        })
        .await;
        self.name_source_made(cx, EntityKind::Organization, which, &domains, outcome)
            .await
    }

    /// Checks a company patch before any row is touched: the cleaned name, website and source.
    pub(crate) async fn prep_company_patch(
        &self,
        patch: &CompanyPatch,
    ) -> Result<CompanyPrep, Failure> {
        let name = patch.name.as_deref().map(clean_name).transpose()?;
        let website = match &patch.website {
            Some(Some(w)) => Some(Some(normalize_website(w).map_err(|_| {
                invalid(
                    "/website",
                    "The website must start with http:// or https://, or be a bare domain.",
                )
            })?)),
            Some(None) => Some(None),
            None => None,
        };
        let source = match &patch.source {
            Some(Some(s)) => Some(Some(clean_text("/source", s)?)),
            Some(None) => Some(None),
            None => None,
        };
        if matches!(patch.status, Some(CompanyStatus::Merged)) {
            return Err(invalid(
                "/status",
                "A company is merged by the merge operation only.",
            )
            .into());
        }
        if let Some(Some(owner)) = patch.owner_id {
            self.check_owner(Some(owner.as_uuid()), "/owner_id").await?;
        }
        Ok((name, website, source))
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn update_company_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        patch: CompanyPatch,
        name: Option<String>,
        website: Option<Option<crate::matching::normalize::NormalizedWebsite>>,
        source: Option<Option<String>>,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        let old = repo::read_company(tx, cx.principal(), which, false, true).await?;
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if expected.is_some() {
            let current = view::company(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let mut r = old.clone();
        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        if let Some(name) = name {
            r.name = name;
        }
        let mut new_domain = None;
        match website {
            Some(Some(w)) => {
                r.website = Some(w.website);
                new_domain = Some(w.domain);
            }
            Some(None) => r.website = None,
            None => {}
        }
        if let Some(source) = source {
            r.source = source;
        }
        if let Some(owner) = patch.owner_id {
            r.owner_id = owner.as_ref().map(UserId::as_uuid);
        }
        if let Some(relationship) = patch.relationship {
            r.relationship = relationship.map(|x| x.as_str().to_owned());
        }
        if let Some(status) = patch.status {
            r.status = status.as_str().to_owned();
        }
        let mut custom_changes = BTreeMap::new();
        if let Some(values) = &patch.custom {
            let (merged, c) = custom::merge(
                tx,
                FieldEntity::Company,
                repo::project_of(r.project_id),
                &r.custom,
                values,
            )
            .await?;
            r.custom = Value::Object(merged);
            custom_changes = c;
        }
        diff(&mut changes, "name", &old.name, &r.name)?;
        diff(&mut changes, "website", &old.website, &r.website)?;
        diff(&mut changes, "owner_id", &old.owner_id, &r.owner_id)?;
        diff(&mut changes, "source", &old.source, &r.source)?;
        diff(
            &mut changes,
            "relationship",
            &old.relationship,
            &r.relationship,
        )?;
        diff(&mut changes, "status", &old.status, &r.status)?;
        changes.extend(custom_changes);
        // A website whose domain the company lacks becomes its primary domain only when it has
        // none (CRM-FR-07); a domain another company holds is a conflict then.
        let mut domains_before = None;
        if let Some(domain) = new_domain {
            let have: Vec<String> = sqlx::query_scalar(
                "SELECT domain FROM crm.company_domain WHERE company_id = $1 ORDER BY is_primary DESC, domain",
            )
            .bind(r.id)
            .fetch_all(&mut **tx)
            .await?;
            if have.is_empty() {
                if let Some(holder) =
                    domain_holder(tx, cx.principal(), repo::project_of(r.project_id), &domain)
                        .await?
                {
                    return Err(CrmError::Conflict {
                        existing: holder.readable_key,
                    }
                    .into());
                }
                sqlx::query(
                    "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
                     VALUES ($1,$2,true,'website',$3,$4)",
                )
                .bind(&domain)
                .bind(r.id)
                .bind(cx.now())
                .bind(r.project_id)
                .execute(&mut **tx)
                .await?;
                domains_before = Some((have, vec![domain]));
            }
        }
        if let Some((from, to)) = &domains_before {
            changes.insert(
                "domains".into(),
                FieldChange {
                    from: json!(from),
                    to: json!(to),
                },
            );
        }
        if changes.is_empty() {
            return view::company(tx, &self.currencies(), cx.principal(), &old).await;
        }
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_company(tx, &r).await?;
        mirror::mirror_company(tx, self.dir(), r.id).await?;
        provenance::apply(tx, cx, r.id, &changes, &self.source(cx)).await?;
        if changes.contains_key("name") || changes.contains_key("status") {
            self.mirror_titles(tx, cx, &r, changes.contains_key("name"))
                .await?;
        }
        self.emit(
            tx,
            "crm.company.updated",
            &r.key(),
            r.id,
            r.version,
            &CompanyUpdatedV1 {
                changes: changes.clone(),
            },
            acl_snapshot(&r.guard())?,
            facets(&r),
        )
        .await?;
        if changes
            .get("status")
            .is_some_and(|c| c.to == json!("hidden"))
        {
            self.emit(
                tx,
                "crm.company.hidden",
                &r.key(),
                r.id,
                r.version,
                &CompanyHiddenV1 {},
                acl_snapshot(&r.guard())?,
                facets(&r),
            )
            .await?;
        }
        if let Some((_, to)) = &domains_before {
            for d in to {
                self.emit(
                    tx,
                    "crm.company.domain_added",
                    &r.key(),
                    r.id,
                    r.version,
                    &CompanyDomainAddedV1 {
                        domain: d.clone(),
                        primary: true,
                    },
                    acl_snapshot(&r.guard())?,
                    facets(&r),
                )
                .await?;
            }
        }
        self.refresh_deals(tx, cx, &r, &changes).await?;
        view::company(tx, &self.currencies(), cx.principal(), &r).await
    }

    /// Company name and status feed the graph titles of the company and its deals.
    pub(crate) async fn mirror_titles(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        r: &CompanyRow,
        renamed: bool,
    ) -> Result<(), Failure> {
        let _ = cx;
        self.deps
            .graph
            .update_entity(
                tx,
                r.id,
                EntityMetaPatch {
                    title: Some(r.name.clone()),
                    chip_state: Some(Some(r.status.clone())),
                    acl: None,
                },
            )
            .await?;
        if renamed {
            let ids: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM crm.deal WHERE company_id = $1 AND deleted_at IS NULL AND status <> 'merged' ORDER BY id",
            )
            .bind(r.id)
            .fetch_all(&mut **tx)
            .await?;
            for id in ids {
                self.deps
                    .graph
                    .update_entity(
                        tx,
                        id,
                        EntityMetaPatch {
                            title: Some(r.name.clone()),
                            chip_state: None,
                            acl: None,
                        },
                    )
                    .await?;
            }
        }
        Ok(())
    }

    /// After a company change: a rename emits the open deal's `updated` with `company_name`, and
    /// a changed seat count recomputes the value of open deals under the per-unit rule, in
    /// this transaction.
    pub(crate) async fn refresh_deals(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &CompanyRow,
        changes: &BTreeMap<String, FieldChange>,
    ) -> Result<(), Failure> {
        self.refresh_deals_forced(tx, cx, company, changes, &[])
            .await
    }

    /// `refresh_deals`, plus the deals in `forced` (deals a merge moved here): their open,
    /// non-manual values are recomputed from the company's final fields whatever `changes` holds.
    pub(crate) async fn refresh_deals_forced(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        company: &CompanyRow,
        changes: &BTreeMap<String, FieldChange>,
        forced: &[Uuid],
    ) -> Result<(), Failure> {
        let renamed = changes.get("name");
        let units = changes.keys().any(|k| k.starts_with("custom."));
        if renamed.is_none() && !units && forced.is_empty() {
            return Ok(());
        }
        let system = Principal::system();
        let mut q = sqlx::QueryBuilder::new(format!("{} WHERE d.company_id = ", repo::DEAL_SELECT));
        q.push_bind(company.id)
            .push(" AND d.status = 'open' AND d.deleted_at IS NULL ORDER BY d.id FOR UPDATE OF d");
        let rows = q.build().fetch_all(&mut **tx).await?;
        for raw in &rows {
            let old: DealRow = repo::deal_of(raw)?;
            let mut d = old.clone();
            let mut deal_changes = BTreeMap::new();
            if let Some(c) = renamed {
                deal_changes.insert("company_name".to_owned(), c.clone());
            }
            if !d.value_is_manual
                && (units || forced.contains(&d.id))
                && let Some(c) = self.recompute_value(tx, &d, &company.custom).await?
            {
                pricing::set_value(&mut d, &c);
                diff(
                    &mut deal_changes,
                    "value_cents",
                    &old.value_cents,
                    &d.value_cents,
                )?;
                diff(
                    &mut deal_changes,
                    "value_one_time_cents",
                    &old.value_one_time_cents,
                    &d.value_one_time_cents,
                )?;
            }
            if deal_changes.is_empty() {
                continue;
            }
            d.version = next_version(old.version)?;
            d.updated_at = cx.now();
            d.updated_by = cx.actor().user_id().as_uuid();
            d.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
            repo::save_deal(tx, &d).await?;
            d.company_name.clone_from(&company.name);
            self.emit(
                tx,
                "crm.deal.updated",
                &d.key(),
                d.id,
                d.version,
                &DealUpdatedV1 {
                    company_id: d.company_id,
                    changes: deal_changes,
                },
                acl_snapshot(&d.guard())?,
                super::deals::facets(&d),
            )
            .await?;
        }
        let _ = system;
        Ok(())
    }

    pub(crate) async fn delete_company_in(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move {
                s.lifecycle(tx, &cx, which, expected, true)
                    .await
                    .map(|_| ())
            })
        })
        .await
    }

    pub(crate) async fn restore_company_in(&self, cx: &Ctx, key: &str) -> Result<Company, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx) = (s.clone(), caller.clone());
            Box::pin(async move {
                let row = s.lifecycle(tx, &cx, which, None, false).await?;
                view::company(tx, &s.currencies(), cx.principal(), &row).await
            })
        })
        .await
    }

    /// Delete or restore: only the company's creator or an administrator, never agents.
    pub(crate) async fn lifecycle(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        expected: Option<Version>,
        delete: bool,
    ) -> Result<CompanyRow, Failure> {
        let old = repo::read_company(tx, cx.principal(), which, !delete, true).await?;
        if delete == old.deleted_at.is_some() {
            return Err(CrmError::NotFound.into());
        }
        require_row(cx, Action::Delete, &old.guard())?;
        // Deleting or restoring cascades to the deals: not inside an archived project.
        self.writable(cx, old.project_id).await?;
        if is_agent(cx)
            || !(cx.principal().role == wrapt_core::principal::Role::Admin
                || old.created_by == cx.actor().user_id().as_uuid())
        {
            return Err(CrmError::Forbidden.into());
        }
        if !delete {
            let live: bool = sqlx::query_scalar(
                "SELECT $1::timestamptz > $2::timestamptz - make_interval(days => $3::int)",
            )
            .bind(old.deleted_at)
            .bind(cx.now())
            .bind(i32::try_from(TRASH_DAYS).map_err(unavailable)?)
            .fetch_one(&mut **tx)
            .await?;
            if !live {
                return Err(CrmError::NotFound.into());
            }
        } else if expected.is_some() {
            let current = view::company(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let mut r = old.clone();
        r.deleted_at = if delete { Some(cx.now()) } else { None };
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_company(tx, &r).await?;
        // Another plugin that still asserts the company in the Directory keeps it (and its graph
        // entity) active; the CRM's row is in the trash either way (ADR-0126 section 10).
        let kept = if delete {
            mirror::mirror_company_row(tx, self.dir(), r.id).await?
        } else {
            mirror::mirror_restored_company(tx, self.dir(), r.id).await?;
            false
        };
        if !delete {
            // Restored open deals go back into columns that may have changed: take each column
            // lock (in id order) before any deal row lock.
            let stages: Vec<Uuid> = sqlx::query_scalar(
                "SELECT DISTINCT stage_id FROM crm.deal WHERE company_id = $1 AND deleted_at = $2 \
                 AND status = 'open' ORDER BY stage_id",
            )
            .bind(r.id)
            .bind(old.deleted_at)
            .fetch_all(&mut **tx)
            .await?;
            for stage in stages {
                super::ordering::column_lock(tx, stage).await?;
            }
        }
        let deal_ids: Vec<Uuid> = if delete {
            sqlx::query_scalar(
                "SELECT id FROM crm.deal WHERE company_id = $1 AND deleted_at IS NULL AND status <> 'merged' \
                 ORDER BY id FOR UPDATE",
            )
            .bind(r.id)
            .fetch_all(&mut **tx)
            .await?
        } else {
            sqlx::query_scalar(
                "SELECT id FROM crm.deal WHERE company_id = $1 AND deleted_at = $2 AND status <> 'merged' \
                 ORDER BY id FOR UPDATE",
            )
            .bind(r.id)
            .bind(old.deleted_at)
            .fetch_all(&mut **tx)
            .await?
        };
        if delete {
            if !kept {
                self.deps.graph.delete(tx, r.id).await?;
            }
        } else if self.deps.graph.entity_states(tx, &[r.id]).await?.get(&r.id)
            != Some(&EntityState::Active)
        {
            self.deps.graph.restore(tx, r.id).await?;
        }
        for id in deal_ids {
            let raw = sqlx::QueryBuilder::<sqlx::Postgres>::new(format!(
                "{} WHERE d.id = ",
                repo::DEAL_SELECT
            ))
            .push_bind(id)
            .build()
            .fetch_one(&mut **tx)
            .await?;
            let mut d = repo::deal_of(&raw)?;
            d.deleted_at = r.deleted_at;
            d.version = next_version(d.version)?;
            d.updated_at = cx.now();
            d.updated_by = r.updated_by;
            d.updated_via = r.updated_via.clone();
            if !delete && d.status == "open" {
                let taken: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM crm.deal WHERE stage_id = $1 AND rank = $2 \
                     AND status = 'open' AND deleted_at IS NULL AND id <> $3)",
                )
                .bind(d.stage_id)
                .bind(&d.rank)
                .bind(d.id)
                .fetch_one(&mut **tx)
                .await?;
                if taken {
                    d.rank = super::ordering::top_rank(tx, d.stage_id, d.id).await?;
                }
            }
            repo::save_deal(tx, &d).await?;
            if delete {
                self.deps.graph.delete(tx, d.id).await?;
            } else {
                self.deps.graph.restore(tx, d.id).await?;
            }
            let kind = if delete {
                "crm.deal.deleted"
            } else {
                "crm.deal.restored"
            };
            if delete {
                self.emit(
                    tx,
                    kind,
                    &d.key(),
                    d.id,
                    d.version,
                    &DealDeletedV1 {},
                    acl_snapshot(&d.guard())?,
                    super::deals::facets(&d),
                )
                .await?;
            } else {
                self.emit(
                    tx,
                    kind,
                    &d.key(),
                    d.id,
                    d.version,
                    &DealRestoredV1 {},
                    acl_snapshot(&d.guard())?,
                    super::deals::facets(&d),
                )
                .await?;
            }
        }
        if delete {
            self.emit(
                tx,
                "crm.company.deleted",
                &r.key(),
                r.id,
                r.version,
                &CompanyDeletedV1 {},
                acl_snapshot(&r.guard())?,
                facets(&r),
            )
            .await?;
        } else {
            self.emit(
                tx,
                "crm.company.restored",
                &r.key(),
                r.id,
                r.version,
                &CompanyRestoredV1 {},
                acl_snapshot(&r.guard())?,
                facets(&r),
            )
            .await?;
        }
        Ok(r)
    }

    pub(crate) async fn add_domain_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: AddDomain,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let domain = normalize_domain(&input.domain).map_err(|_| domain_error("/domain"))?;
        let (s, caller) = (self.clone(), cx.clone());
        let outcome = in_tx(&self.deps.db, cx, {
            let domain = domain.clone();
            move |tx| {
                let (s, cx, domain) = (s.clone(), caller.clone(), domain.clone());
                Box::pin(async move {
                    s.domain_change(tx, &cx, which, expected, &domain, Some(input.primary))
                        .await
                })
            }
        })
        .await;
        let outcome = match outcome {
            Err(Failure::Db(DbError::Conflict {
                constraint: Some(ref name),
                ..
            })) if is_domain_conflict(name) => {
                let mut tx = self.begin(cx).await?;
                let (number, id) = match which {
                    Which::Number(n) => (n, Uuid::nil()),
                    Which::Id(id) => (-1, id),
                };
                let project: Option<Uuid> = sqlx::query_scalar(
                    "SELECT project_id FROM crm.company WHERE number = $1 OR id = $2",
                )
                .bind(number)
                .bind(id)
                .fetch_optional(&mut *tx)
                .await?
                .flatten();
                let existing = self
                    .first_held(
                        &mut tx,
                        cx.principal(),
                        repo::project_of(project),
                        [domain.as_str()],
                    )
                    .await?
                    .flatten();
                Err(CrmError::Conflict { existing }.into())
            }
            other => other,
        };
        self.name_source_made(cx, EntityKind::Organization, which, &[domain], outcome)
            .await
    }

    pub(crate) async fn remove_domain_in(
        &self,
        cx: &Ctx,
        key: &str,
        domain: &str,
        expected: Option<Version>,
    ) -> Result<Company, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(COMPANY, key).ok_or(CrmError::NotFound)?;
        let domain = normalize_domain(domain).map_err(|_| CrmError::NotFound)?;
        let (s, caller) = (self.clone(), cx.clone());
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, domain) = (s.clone(), caller.clone(), domain.clone());
            Box::pin(async move {
                s.domain_change(tx, &cx, which, expected, &domain, None)
                    .await
            })
        })
        .await
    }

    /// Adds (`primary` is `Some`) or removes (`None`) one domain of a locked company.
    async fn domain_change(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: Which,
        expected: Option<Version>,
        domain: &str,
        primary: Option<bool>,
    ) -> Result<Company, Failure> {
        let old = repo::read_company(tx, cx.principal(), which, false, true).await?;
        self.require_write(cx, &old.guard()).await?;
        self.agent_write(cx, expected)?;
        if expected.is_some() {
            let current = view::company(tx, &self.currencies(), cx.principal(), &old).await?;
            Service::stale(expected, old.version, old.id, &current)?;
        }
        let before: Vec<String> = sqlx::query_scalar(
            "SELECT domain FROM crm.company_domain WHERE company_id = $1 ORDER BY is_primary DESC, domain",
        )
        .bind(old.id)
        .fetch_all(&mut **tx)
        .await?;
        let mut added = false;
        match primary {
            Some(make_primary) => {
                if before.iter().any(|d| d == domain) {
                    if !(make_primary && before.first().map(String::as_str) != Some(domain)) {
                        return view::company(tx, &self.currencies(), cx.principal(), &old).await;
                    }
                    sqlx::query("UPDATE crm.company_domain SET is_primary = false WHERE company_id = $1 AND is_primary")
                        .bind(old.id)
                        .execute(&mut **tx)
                        .await?;
                    sqlx::query(
                        "UPDATE crm.company_domain SET is_primary = true WHERE domain = $1 AND company_id = $2",
                    )
                    .bind(domain)
                    .bind(old.id)
                    .execute(&mut **tx)
                    .await?;
                } else {
                    if let Some(holder) =
                        domain_holder(tx, cx.principal(), repo::project_of(old.project_id), domain)
                            .await?
                    {
                        return Err(CrmError::Conflict {
                            existing: holder.readable_key,
                        }
                        .into());
                    }
                    let first = before.is_empty() || make_primary;
                    if first {
                        sqlx::query("UPDATE crm.company_domain SET is_primary = false WHERE company_id = $1 AND is_primary")
                            .bind(old.id)
                            .execute(&mut **tx)
                            .await?;
                    }
                    sqlx::query(
                        "INSERT INTO crm.company_domain (domain, company_id, is_primary, source, created_at, project_id) \
                         VALUES ($1,$2,$3,'manual',$4,$5)",
                    )
                    .bind(domain)
                    .bind(old.id)
                    .bind(first)
                    .bind(cx.now())
                    .bind(old.project_id)
                    .execute(&mut **tx)
                    .await?;
                    added = true;
                }
            }
            None => {
                if !before.iter().any(|d| d == domain) {
                    return Err(CrmError::NotFound.into());
                }
                if before.len() == 1 {
                    return Err(invalid("/domain", "A company keeps at least one domain.").into());
                }
                let was_primary = before.first().map(String::as_str) == Some(domain);
                sqlx::query("DELETE FROM crm.company_domain WHERE domain = $1 AND company_id = $2")
                    .bind(domain)
                    .bind(old.id)
                    .execute(&mut **tx)
                    .await?;
                if was_primary {
                    sqlx::query(
                        "UPDATE crm.company_domain SET is_primary = true WHERE company_id = $1 AND domain = \
                         (SELECT domain FROM crm.company_domain WHERE company_id = $1 ORDER BY created_at, domain LIMIT 1)",
                    )
                    .bind(old.id)
                    .execute(&mut **tx)
                    .await?;
                }
            }
        }
        let after: Vec<String> = sqlx::query_scalar(
            "SELECT domain FROM crm.company_domain WHERE company_id = $1 ORDER BY is_primary DESC, domain",
        )
        .bind(old.id)
        .fetch_all(&mut **tx)
        .await?;
        let mut r = old.clone();
        r.version = next_version(old.version)?;
        r.updated_at = cx.now();
        r.updated_by = cx.actor().user_id().as_uuid();
        r.updated_via = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        repo::save_company(tx, &r).await?;
        mirror::mirror_company(tx, self.dir(), r.id).await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "domains".to_owned(),
            FieldChange {
                from: json!(before),
                to: json!(after),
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
            facets(&r),
        )
        .await?;
        if primary.is_some() && (added || before.first() != after.first()) {
            self.emit(
                tx,
                "crm.company.domain_added",
                &r.key(),
                r.id,
                r.version,
                &CompanyDomainAddedV1 {
                    domain: domain.to_owned(),
                    primary: after.first().map(String::as_str) == Some(domain),
                },
                acl_snapshot(&r.guard())?,
                facets(&r),
            )
            .await?;
        } else if primary.is_none() {
            self.emit(
                tx,
                "crm.company.domain_removed",
                &r.key(),
                r.id,
                r.version,
                &CompanyDomainRemovedV1 {
                    domain: domain.to_owned(),
                },
                acl_snapshot(&r.guard())?,
                facets(&r),
            )
            .await?;
        }
        view::company(tx, &self.currencies(), cx.principal(), &r).await
    }
}

/// Who holds a domain.
pub(crate) struct Holder {
    /// Its id.
    pub(crate) id: Uuid,
    /// The holder's key when the viewer can read the live company; trashed or unreadable holders
    /// are not named.
    pub(crate) readable_key: Option<String>,
}

pub(crate) async fn domain_holder(
    tx: &mut Tx,
    p: &Principal,
    project: Uuid,
    domain: &str,
) -> Result<Option<Holder>, Failure> {
    let mut q = sqlx::QueryBuilder::new("SELECT c.id, c.number, c.deleted_at, (");
    repo::visible(&mut q, p, "c")?;
    q.push(") AS readable FROM crm.company_domain d JOIN crm.company c ON c.id = d.company_id WHERE d.domain = ")
        .push_bind(domain.to_owned());
    q.push(" AND ");
    repo::push_in_project(&mut q, "c.project_id", project);
    let Some(row) = q.build().fetch_optional(&mut **tx).await? else {
        return Ok(None);
    };
    let number: i64 = row.try_get("number")?;
    let deleted: Option<wrapt_core::Timestamp> = row.try_get("deleted_at")?;
    let readable: bool = row.try_get("readable")?;
    Ok(Some(Holder {
        id: row.try_get("id")?,
        readable_key: (readable && deleted.is_none()).then(|| format!("{COMPANY}-{number}")),
    }))
}

/// Parses a prefix-checked key without allocating; used by the HTTP layer.
#[allow(dead_code)]
pub(crate) fn company_prefix() -> Prefix {
    COMPANY
}

/// The relationship a DTO shows when none was set by hand.
#[allow(dead_code)]
pub(crate) fn default_relationship(open: bool) -> Option<Relationship> {
    open.then_some(Relationship::Prospect)
}
