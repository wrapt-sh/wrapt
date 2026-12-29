//! The Directory resolver (ADR-0126 sections 3 and 8, plan DR4 task D4): the CRM's matching and
//! key reads over the Directory's tables, with the same answers. Where a step has a twin in the
//! CRM (`company_for`, `person_for`, `company_lookup`, `company_names_in`, `get_company`,
//! `get_person`, `companies_csv`) it says so; the order of the steps, the filters and the
//! visibility predicate are the twin's.
//!
//! The answer to "is this address erased?" comes from the ledgers the composition root hands in
//! ([`ErasedLedger`]): the CRM keeps a keyed hash of the match keys it erased, which cannot be
//! converted (ADR-0126 section 10), so the Directory asks it through a port.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use sqlx::postgres::PgRow;
use sqlx::{PgConnection, Postgres, QueryBuilder, Row};
use uuid::Uuid;
use wrapt_authz::{
    ModuleTerm, ProjectScope, ProjectTerm, Visible, visibility_predicate_in_project,
};
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_core::refs::HumanKey;
use wrapt_db::fragment;
use wrapt_directory_api::{
    DirectoryError, DirectoryResolver, EntityLookup, ErasedLedger, ErasedProbe, KeyedOrganization,
    KeyedPerson, MAX_BRIEFS, MeetingOverride, Organization, OrganizationBrief,
    OrganizationResolution, OrganizationStatus, PersonResolution, PersonStatus, ProjectFilter,
    ResolveRule, ResolvedRef,
};
use wrapt_identifiers::{NormalizedEmail, normalize_domain, normalize_email, normalize_host};

use crate::creation::Records;
use crate::reads::{DirectoryReader, organization, person};

/// What the resolver needs besides the database. The composition root builds it once.
#[derive(Clone)]
pub struct ResolverConfig {
    /// The module whose access rules apply to people and organizations until DR5b moves them to
    /// the Directory (design D2): the CRM.
    pub access_module: String,
    /// The project the instance-wide match overrides are filed under (the CRM has no project on
    /// them): overrides stored there apply to every project.
    pub instance_project: Uuid,
    /// The workspace's own domains (`workspace_domains` of the identity configuration, the same
    /// list the CRM reads).
    pub workspace_domains: Vec<String>,
    /// The ledgers of erased addresses; an address in any of them is erased.
    pub erased: Vec<Arc<dyn ErasedLedger>>,
    /// More ledgers that only `ensure_person` asks before it creates a person: formats of an
    /// address that the CRM's matching never checked (the privacy service's tombstones, Analytics'
    /// email tombstones, ADR-0126 section 10). Reads do not consult them, so every resolver
    /// answer stays the CRM's (DR4).
    pub creation_erased: Vec<Arc<dyn ErasedLedger>>,
}

impl std::fmt::Debug for ResolverConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolverConfig").finish_non_exhaustive()
    }
}

type Done<T> = Result<T, DirectoryError>;

fn db(error: sqlx::Error) -> DirectoryError {
    crate::writes::db_error(&wrapt_db::DbError::from_sqlx(error))
}

fn invalid(what: &str) -> DirectoryError {
    DirectoryError::Invalid(what.to_owned())
}

/// An address or a domain, normalised (the CRM's `Who`).
pub(crate) struct Who {
    pub(crate) email: Option<NormalizedEmail>,
    /// The host as written, without `www.`.
    pub(crate) host: String,
    /// The registrable domain.
    pub(crate) domain: String,
}

pub(crate) fn who_of(input: &str, what: &str) -> Done<Who> {
    if input.contains('@') {
        let email = normalize_email(input).map_err(|_| invalid(what))?;
        let domain = normalize_domain(&email.domain).map_err(|_| invalid(what))?;
        Ok(Who {
            host: email.domain.clone(),
            domain,
            email: Some(email),
        })
    } else {
        Ok(Who {
            host: normalize_host(input).map_err(|_| invalid(what))?,
            domain: normalize_domain(input).map_err(|_| invalid(what))?,
            email: None,
        })
    }
}

/// The CRM's `visible`: the visibility predicate of the access module over `alias`.
fn visible(q: &mut QueryBuilder<Postgres>, p: &Principal, alias: &str, module: &str) -> Done<()> {
    let predicate = visibility_predicate_in_project(
        p,
        alias,
        Visible::Content,
        ModuleTerm::Fixed(module),
        ProjectTerm::own("project_id", ProjectScope::PerProject),
    )
    .map_err(|_| DirectoryError::Internal("predicate".to_owned()))?;
    fragment::push(q, &predicate);
    Ok(())
}

/// The columns of `directory.organization` the row mapping of the reader reads, with an alias.
fn organization_columns(alias: &str) -> String {
    columns(
        alias,
        "number, project_id, name, website, status, merged_into, sources",
    )
}

fn person_columns(alias: &str) -> String {
    columns(
        alias,
        "number, project_id, display_name, status, merged_into, sources",
    )
}

fn columns(alias: &str, own: &str) -> String {
    const STANDARD: &str = "id, version, visibility, acl_principals, data_class, created_at, \
        updated_at, created_by, updated_by, created_via, updated_via, archived_at, deleted_at";
    format!("{STANDARD}, {own}")
        .split(", ")
        .map(|c| format!("{alias}.{c}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Pushes the predicate that says whether the row of the given alias is readable by the asker:
/// the access module's visibility predicate for a principal (the CRM's `visible`), or the
/// writer's own rule (see `ensure.rs`).
pub(crate) type Vis<'a> = &'a (dyn Fn(&mut QueryBuilder<Postgres>, &str) -> Done<()> + Sync);

/// What a lookup found.
pub(crate) enum Found {
    Missing,
    /// The row exists but the caller cannot read it.
    Hidden,
    Hit(ResolvedRef),
}

pub(crate) struct Resolved {
    pub(crate) resolution: OrganizationResolution,
    /// Whether an organization was found (the CRM's `hit`).
    pub(crate) found: bool,
}

impl Resolved {
    fn none(rule: ResolveRule) -> Self {
        Self {
            resolution: OrganizationResolution {
                organization: None,
                rule,
            },
            found: false,
        }
    }
    fn found(hit: ResolvedRef, rule: ResolveRule) -> Self {
        Self {
            resolution: OrganizationResolution {
                organization: Some(hit),
                rule,
            },
            found: true,
        }
    }
}

/// The number a key names (`C-12` is 12) and nothing else: a uuid or a malformed key names no
/// number.
fn number_of(prefix: &str, key: &str) -> Option<i64> {
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix().as_str() != prefix || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok()
}

impl DirectoryReader {
    async fn begin(&self, cx: &Ctx) -> Done<wrapt_db::Tx> {
        wrapt_db::Tx::begin(&self.db, crate::SCHEMA, cx)
            .await
            .map_err(|e| crate::writes::db_error(&e))
    }

    fn config(&self) -> Done<&ResolverConfig> {
        self.resolver.as_deref().ok_or(DirectoryError::Unavailable)
    }

    /// The number of the organization that survives the one with `number` (the CRM's
    /// `canonical_number`): its own, or the one it was merged into.
    async fn canonical_number(c: &mut PgConnection, number: i64) -> Done<i64> {
        let Some(mut at): Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM directory.organization WHERE number = $1")
                .bind(number)
                .fetch_optional(&mut *c)
                .await
                .map_err(db)?
        else {
            return Ok(number);
        };
        let start = at;
        for _ in 0..8 {
            let next: Option<Option<Uuid>> =
                sqlx::query_scalar("SELECT merged_into FROM directory.organization WHERE id = $1")
                    .bind(at)
                    .fetch_optional(&mut *c)
                    .await
                    .map_err(db)?;
            match next.flatten() {
                Some(n) => at = n,
                None => break,
            }
        }
        if at == start {
            return Ok(number);
        }
        let n: Option<i64> =
            sqlx::query_scalar("SELECT number FROM directory.organization WHERE id = $1")
                .bind(at)
                .fetch_optional(&mut *c)
                .await
                .map_err(db)?;
        Ok(n.unwrap_or(number))
    }

    /// The CRM's `company_lookup`: by registrable domain or by number (following a merge).
    async fn organization_lookup(
        c: &mut PgConnection,
        p: &Principal,
        module: &str,
        project: Uuid,
        domain: Option<&str>,
        number: Option<i64>,
    ) -> Done<Found> {
        Self::organization_lookup_with(
            c,
            &|q, alias| visible(q, p, alias, module),
            project,
            domain,
            number,
            Records::Ordinary,
        )
        .await
    }

    /// [`organization_lookup`](Self::organization_lookup) with the readability predicate given.
    /// `records` says which ones a domain finds; a number finds every one.
    pub(crate) async fn organization_lookup_with(
        c: &mut PgConnection,
        vis: Vis<'_>,
        project: Uuid,
        domain: Option<&str>,
        number: Option<i64>,
        records: Records<'_>,
    ) -> Done<Found> {
        let number = match number {
            Some(n) => Some(Self::canonical_number(c, n).await?),
            None => None,
        };
        let mut q = QueryBuilder::new("SELECT o.id, o.number, o.name, (");
        vis(&mut q, "o")?;
        q.push(") AS readable FROM directory.organization o ");
        if let Some(domain) = domain {
            q.push(
                "JOIN directory.identifier i ON i.entity_id = o.id AND i.kind = 'domain' \
                 AND i.valid_to IS NULL WHERE i.value_norm = ",
            )
            .push_bind(domain.to_owned());
            records.push(&mut q, "o");
        } else {
            q.push("WHERE o.number = ").push_bind(number.unwrap_or(-1));
        }
        q.push(" AND o.deleted_at IS NULL AND o.status <> 'merged' AND o.project_id = ")
            .push_bind(project);
        q.push(" ORDER BY o.number LIMIT 1");
        let Some(row) = q.build().fetch_optional(&mut *c).await.map_err(db)? else {
            return Ok(Found::Missing);
        };
        if !row.try_get::<bool, _>("readable").map_err(db)? {
            return Ok(Found::Hidden);
        }
        Ok(Found::Hit(ResolvedRef {
            id: row.try_get("id").map_err(db)?,
            number: row.try_get("number").map_err(db)?,
            name: row.try_get("name").map_err(db)?,
        }))
    }

    /// The CRM's `company_for`: workspace and rule domains, then a hand-made override, then the
    /// domain's organization.
    async fn organization_for(
        &self,
        c: &mut PgConnection,
        cx: &Ctx,
        project: Uuid,
        who: &Who,
        records: Records<'_>,
    ) -> Done<Resolved> {
        let cfg = self.config()?;
        let module = cfg.access_module.as_str();
        let p = cx.principal();
        organization_for_with(
            c,
            cfg,
            &|q, alias| visible(q, p, alias, module),
            project,
            who,
            records,
        )
        .await
    }
}

/// The CRM's `company_for` over a connection, with the readability predicate given: workspace and
/// rule domains, then a hand-made override, then the domain's organization.
pub(crate) async fn organization_for_with(
    c: &mut PgConnection,
    cfg: &ResolverConfig,
    vis: Vis<'_>,
    project: Uuid,
    who: &Who,
    records: Records<'_>,
) -> Done<Resolved> {
    {
        let mut kinds: BTreeSet<String> = BTreeSet::new();
        let internal = cfg
            .workspace_domains
            .iter()
            .any(|d| d.eq_ignore_ascii_case(&who.host) || d.eq_ignore_ascii_case(&who.domain));
        if internal {
            kinds.insert("internal".to_owned());
        }
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT kind FROM directory.domain_rule \
             WHERE pattern = ANY($1) AND (project_id IS NULL OR project_id = $2)",
        )
        .bind(vec![who.host.clone(), who.domain.clone()])
        .bind(project)
        .fetch_all(&mut *c)
        .await
        .map_err(db)?;
        kinds.extend(rows);
        for (kind, rule) in [
            ("internal", ResolveRule::Internal),
            ("ignored", ResolveRule::Ignored),
            ("free_mail", ResolveRule::FreeMail),
            ("disposable", ResolveRule::Disposable),
        ] {
            if kinds.contains(kind) {
                return Ok(Resolved::none(rule));
            }
        }
        // The CRM's overrides belong to the instance: they are filed under one project and apply
        // to every project; a project's own row would win.
        let over = sqlx::query(
            "SELECT target_ref FROM directory.match_override \
             WHERE ((subject_kind = 'email' AND subject_key = $1) \
                 OR (subject_kind = 'domain' AND subject_key = $2)) \
               AND project_id = ANY($3) \
             ORDER BY (subject_kind = 'email') DESC, (project_id = $4) DESC LIMIT 1",
        )
        .bind(who.email.as_ref().map_or("", |e| e.email.as_str()))
        .bind(&who.domain)
        .bind(vec![project, cfg.instance_project])
        .bind(project)
        .fetch_optional(&mut *c)
        .await
        .map_err(db)?;
        if let Some(row) = over {
            let target: Option<String> = row.try_get("target_ref").map_err(db)?;
            let Some(target) = target else {
                return Ok(Resolved::none(ResolveRule::Override));
            };
            if let Some(n) = number_of("C", &target)
                && let Found::Hit(hit) = DirectoryReader::organization_lookup_with(
                    c,
                    vis,
                    project,
                    None,
                    Some(n),
                    records,
                )
                .await?
            {
                return Ok(Resolved::found(hit, ResolveRule::Override));
            }
        }
        Ok(
            match DirectoryReader::organization_lookup_with(
                c,
                vis,
                project,
                Some(&who.domain),
                None,
                records,
            )
            .await?
            {
                Found::Hit(hit) => Resolved::found(hit, ResolveRule::DomainExact),
                Found::Hidden => Resolved::none(ResolveRule::NoMatch),
                Found::Missing => Resolved::none(ResolveRule::UnknownBusinessDomain),
            },
        )
    }
}

/// The person an address belongs to, as [`person_for_with`] found it.
pub(crate) struct PersonHit {
    pub(crate) person: ResolvedRef,
    pub(crate) readable: bool,
    pub(crate) rule: ResolveRule,
    /// The stored address that matched (the identifier's value), its matching key and whether it
    /// is the person's primary one.
    pub(crate) value: String,
    pub(crate) match_key: Option<String>,
    pub(crate) primary: bool,
}

/// The CRM's `person_for` over a connection: the address exactly, then its normalised key.
pub(crate) async fn person_for_with(
    c: &mut PgConnection,
    vis: Vis<'_>,
    project: Uuid,
    n: &NormalizedEmail,
    records: Records<'_>,
) -> Done<Option<PersonHit>> {
    {
        for (column, key, rule) in [
            ("e.value_norm", &n.email, ResolveRule::EmailExact),
            ("e.match_key", &n.match_key, ResolveRule::EmailNormalised),
        ] {
            let mut q = QueryBuilder::new(
                "SELECT p.id, p.number, p.display_name, e.value_norm, e.match_key, e.is_primary, (",
            );
            vis(&mut q, "p")?;
            q.push(format!(
                ") AS readable FROM directory.identifier e JOIN directory.person p ON p.id = e.entity_id \
                 WHERE e.kind = 'email' AND e.valid_to IS NULL AND {column} = "
            ))
            .push_bind(key.clone())
            .push(" AND p.deleted_at IS NULL AND p.status = 'active' AND p.project_id = ")
            .push_bind(project);
            records.push(&mut q, "p");
            q.push(" ORDER BY p.number LIMIT 1");
            if let Some(row) = q.build().fetch_optional(&mut *c).await.map_err(db)? {
                return Ok(Some(PersonHit {
                    person: ResolvedRef {
                        id: row.try_get("id").map_err(db)?,
                        number: row.try_get("number").map_err(db)?,
                        name: row
                            .try_get::<Option<String>, _>("display_name")
                            .map_err(db)?
                            .unwrap_or_default(),
                    },
                    readable: row.try_get("readable").map_err(db)?,
                    rule,
                    value: row.try_get("value_norm").map_err(db)?,
                    match_key: row.try_get("match_key").map_err(db)?,
                    primary: row.try_get("is_primary").map_err(db)?,
                }));
            }
        }
        Ok(None)
    }
}

impl DirectoryReader {
    async fn is_erased(&self, cx: &Ctx, probe: &ErasedProbe<'_>) -> Done<bool> {
        for ledger in &self.config()?.erased {
            if ledger.is_erased(cx, probe).await? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

#[async_trait::async_trait]
impl DirectoryResolver for DirectoryReader {
    async fn resolve_organization(
        &self,
        cx: &Ctx,
        project: Uuid,
        hint: &str,
    ) -> Result<OrganizationResolution, DirectoryError> {
        self.config()?;
        let who = who_of(hint, "domain_or_email")?;
        let mut tx = self.begin(cx).await?;
        let out = self
            .organization_for(&mut tx, cx, project, &who, Records::Ordinary)
            .await;
        let _ = tx.rollback().await;
        out.map(|r| r.resolution)
    }

    async fn resolve_organization_for(
        &self,
        cx: &Ctx,
        project: Uuid,
        hint: &str,
        plugin: &str,
    ) -> Result<OrganizationResolution, DirectoryError> {
        self.config()?;
        let who = who_of(hint, "domain_or_email")?;
        let mut tx = self.begin(cx).await?;
        let out = self
            .organization_for(&mut tx, cx, project, &who, Records::WithMadeBy(plugin))
            .await;
        let _ = tx.rollback().await;
        out.map(|r| r.resolution)
    }

    async fn resolve_person(
        &self,
        cx: &Ctx,
        project: Uuid,
        email: &str,
    ) -> Result<PersonResolution, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let n = normalize_email(email).map_err(|_| invalid("email"))?;
        let who = Who {
            host: n.domain.clone(),
            domain: normalize_domain(&n.domain).map_err(|_| invalid("email"))?,
            email: Some(n.clone()),
        };
        let erased = self
            .is_erased(
                cx,
                &ErasedProbe {
                    email: &n.email,
                    match_key: &n.match_key,
                },
            )
            .await?;
        let mut tx = self.begin(cx).await?;
        let out = async {
            let company = self
                .organization_for(&mut tx, cx, project, &who, Records::Ordinary)
                .await?;
            if erased {
                return Ok(PersonResolution {
                    person: None,
                    organization: None,
                    rule: ResolveRule::Erased,
                });
            }
            let p = cx.principal();
            if let Some(hit) = person_for_with(
                &mut tx,
                &|q, alias| visible(q, p, alias, &module),
                project,
                &n,
                Records::Ordinary,
            )
            .await?
            {
                return Ok(PersonResolution {
                    person: hit.readable.then_some(hit.person),
                    organization: company.resolution.organization,
                    rule: hit.rule,
                });
            }
            let rule = if company.found {
                ResolveRule::NoMatch
            } else {
                company.resolution.rule
            };
            Ok(PersonResolution {
                person: None,
                organization: company.resolution.organization,
                rule,
            })
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    async fn meeting_override(
        &self,
        cx: &Ctx,
        project: Uuid,
        meeting_ref: &str,
    ) -> Result<MeetingOverride, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let mut tx = self.begin(cx).await?;
        let out = async {
            // The CRM keeps one override per meeting for the whole instance; the Directory files
            // it under one project, so the asked project's row would win, then any.
            let row = sqlx::query(
                "SELECT target_ref FROM directory.match_override \
                 WHERE subject_kind = 'meeting' AND subject_key = $1 \
                 ORDER BY (project_id = $2) DESC, id LIMIT 1",
            )
            .bind(meeting_ref)
            .bind(project)
            .fetch_optional(&mut *tx)
            .await
            .map_err(db)?;
            let Some(row) = row else {
                return Ok(MeetingOverride::None);
            };
            let target: Option<String> = row.try_get("target_ref").map_err(db)?;
            let Some(target) = target else {
                return Ok(MeetingOverride::NoCompany);
            };
            let Some(n) = number_of("C", &target) else {
                return Ok(MeetingOverride::None);
            };
            Ok(
                match Self::organization_lookup(
                    &mut tx,
                    cx.principal(),
                    &module,
                    project,
                    None,
                    Some(n),
                )
                .await?
                {
                    Found::Hit(hit) => MeetingOverride::Company(hit),
                    _ => MeetingOverride::None,
                },
            )
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    async fn organization_by(
        &self,
        cx: &Ctx,
        which: EntityLookup,
    ) -> Result<Option<KeyedOrganization>, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let mut tx = self.begin(cx).await?;
        let out = async {
            let Some(row) = Self::organization_row(&mut tx, cx, &module, which).await? else {
                return Ok(None);
            };
            if row.row.status != OrganizationStatus::Merged {
                return Ok(Some(KeyedOrganization {
                    organization: row,
                    redirected_from: None,
                    asked: None,
                }));
            }
            let asked = row.row.number;
            let Some(survivor) = row.row.merged_into else {
                return Ok(None);
            };
            // The survivor is read as the CRM's `read_company` does: a merged survivor is no
            // answer.
            Ok(
                Self::organization_row(&mut tx, cx, &module, EntityLookup::Id(survivor))
                    .await?
                    .filter(|s| s.row.status != OrganizationStatus::Merged)
                    .map(|organization| KeyedOrganization {
                        organization,
                        redirected_from: Some(asked),
                        asked: Some(row),
                    }),
            )
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    async fn person_by(
        &self,
        cx: &Ctx,
        which: EntityLookup,
    ) -> Result<Option<KeyedPerson>, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let mut tx = self.begin(cx).await?;
        let out = async {
            let Some(row) = Self::person_row(&mut tx, cx, &module, which).await? else {
                return Ok(None);
            };
            if row.row.status != PersonStatus::Merged {
                return Ok(Some(KeyedPerson {
                    person: row,
                    redirected_from: None,
                    asked: None,
                }));
            }
            let asked = row.row.number;
            let Some(survivor) = row.row.merged_into else {
                return Ok(None);
            };
            Ok(
                Self::person_row(&mut tx, cx, &module, EntityLookup::Id(survivor))
                    .await?
                    .filter(|s| s.row.status != PersonStatus::Merged)
                    .map(|person| KeyedPerson {
                        person,
                        redirected_from: Some(asked),
                        asked: Some(row),
                    }),
            )
        }
        .await;
        let _ = tx.rollback().await;
        out
    }

    async fn organization_briefs(
        &self,
        cx: &Ctx,
        which: &[EntityLookup],
    ) -> Result<Vec<OrganizationBrief>, DirectoryError> {
        if which.len() > MAX_BRIEFS {
            return Err(invalid("keys"));
        }
        let module = self.config()?.access_module.clone();
        let mut numbers: Vec<i64> = Vec::new();
        let mut ids: Vec<Uuid> = Vec::new();
        for w in which {
            match w {
                EntityLookup::Number(n) => numbers.push(*n),
                EntityLookup::Id(id) => ids.push(*id),
            }
        }
        if numbers.is_empty() && ids.is_empty() {
            return Ok(Vec::new());
        }
        // `a` is the asked organization, `o` the one that answers: `a` itself, or its survivor
        // when `a` is merged. Both must be readable.
        let mut q = QueryBuilder::new(
            "SELECT a.id AS asked_id, a.number AS asked_number, o.id, o.number, o.name \
             FROM directory.organization a \
             JOIN directory.organization o ON o.id = CASE WHEN a.status = 'merged' \
                                                    THEN a.merged_into ELSE a.id END \
             WHERE (a.number = ANY(",
        );
        q.push_bind(numbers)
            .push(") OR a.id = ANY(")
            .push_bind(ids)
            .push(")) AND a.deleted_at IS NULL AND o.deleted_at IS NULL AND (");
        visible(&mut q, cx.principal(), "a", &module)?;
        q.push(") AND (");
        visible(&mut q, cx.principal(), "o", &module)?;
        q.push(")");
        let mut tx = self.begin(cx).await?;
        let rows = q.build().fetch_all(&mut *tx).await;
        let _ = tx.rollback().await;
        let rows = rows.map_err(db)?;
        let mut by_number: HashMap<i64, (Uuid, OrganizationBrief)> = HashMap::new();
        let mut by_id: HashMap<Uuid, (Uuid, OrganizationBrief)> = HashMap::new();
        for row in &rows {
            let id: Uuid = row.try_get("id").map_err(db)?;
            let asked_id: Uuid = row.try_get("asked_id").map_err(db)?;
            let asked_number: i64 = row.try_get("asked_number").map_err(db)?;
            let brief = OrganizationBrief {
                id,
                number: row.try_get("number").map_err(db)?,
                name: row.try_get("name").map_err(db)?,
                redirected_from: (asked_id != id).then_some(asked_number),
            };
            by_number.insert(asked_number, (asked_id, brief.clone()));
            by_id.insert(asked_id, (asked_id, brief));
        }
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for w in which {
            let found = match w {
                EntityLookup::Number(n) => by_number.get(n),
                EntityLookup::Id(id) => by_id.get(id),
            };
            if let Some((asked_id, brief)) = found
                && seen.insert(*asked_id)
            {
                out.push(brief.clone());
            }
        }
        Ok(out)
    }

    async fn organization_page(
        &self,
        cx: &Ctx,
        filter: &ProjectFilter,
        after: Option<i64>,
        limit: i64,
    ) -> Result<Vec<Organization>, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let mut q = QueryBuilder::new(format!(
            "SELECT {} FROM directory.organization o WHERE o.deleted_at IS NULL AND NOT {} AND (",
            organization_columns("o"),
            crate::creation::source_made("o")
        ));
        visible(&mut q, cx.principal(), "o", &module)?;
        q.push(")");
        match filter {
            ProjectFilter::Any => {}
            ProjectFilter::One(id) => {
                q.push(" AND o.project_id = ").push_bind(*id);
            }
            ProjectFilter::Many(ids) => {
                q.push(" AND o.project_id = ANY(")
                    .push_bind(ids.clone())
                    .push(")");
            }
        }
        q.push(" AND (")
            .push_bind(after)
            .push("::bigint IS NULL OR o.number > ")
            .push_bind(after)
            .push(") ORDER BY o.number LIMIT ")
            .push_bind(limit);
        let mut tx = self.begin(cx).await?;
        let rows = q.build().fetch_all(&mut *tx).await;
        let _ = tx.rollback().await;
        rows.map_err(db)?
            .iter()
            .map(|r| organization(r).map_err(db))
            .collect()
    }

    async fn account_organization(
        &self,
        cx: &Ctx,
        account_key: &str,
    ) -> Result<Option<ResolvedRef>, DirectoryError> {
        let module = self.config()?.access_module.clone();
        let mut q = QueryBuilder::new(
            "SELECT o.id, o.number, o.name FROM directory.relation r \
             JOIN directory.account a ON a.id = r.to_id \
             JOIN directory.organization o ON o.id = r.from_id \
             WHERE r.kind = 'billed_as' AND r.valid_to IS NULL AND a.external_key = ",
        );
        q.push_bind(account_key.to_owned()).push(" AND (");
        visible(&mut q, cx.principal(), "o", &module)?;
        q.push(") ORDER BY r.valid_from DESC, o.number DESC LIMIT 1");
        let mut tx = self.begin(cx).await?;
        let row = q.build().fetch_optional(&mut *tx).await;
        let _ = tx.rollback().await;
        row.map_err(db)?
            .map(|r| {
                Ok(ResolvedRef {
                    id: r.try_get("id").map_err(db)?,
                    number: r.try_get("number").map_err(db)?,
                    name: r.try_get("name").map_err(db)?,
                })
            })
            .transpose()
    }
}

impl DirectoryReader {
    /// An organization by number or id that the caller may read and that is not trashed (the CRM's
    /// `read_company_any`).
    async fn organization_row(
        c: &mut PgConnection,
        cx: &Ctx,
        module: &str,
        which: EntityLookup,
    ) -> Done<Option<Organization>> {
        let mut q = QueryBuilder::new(format!(
            "SELECT {} FROM directory.organization o WHERE o.deleted_at IS NULL AND ",
            organization_columns("o")
        ));
        match which {
            EntityLookup::Number(n) => q.push("o.number = ").push_bind(n),
            EntityLookup::Id(id) => q.push("o.id = ").push_bind(id),
        };
        q.push(" AND (");
        visible(&mut q, cx.principal(), "o", module)?;
        q.push(")");
        let row: Option<PgRow> = q.build().fetch_optional(&mut *c).await.map_err(db)?;
        row.as_ref()
            .map(|r| organization(r).map_err(db))
            .transpose()
    }

    /// A person, as [`organization_row`](Self::organization_row) (the CRM's `read_person_any`).
    async fn person_row(
        c: &mut PgConnection,
        cx: &Ctx,
        module: &str,
        which: EntityLookup,
    ) -> Done<Option<wrapt_directory_api::Person>> {
        let mut q = QueryBuilder::new(format!(
            "SELECT {} FROM directory.person o WHERE o.deleted_at IS NULL AND ",
            person_columns("o")
        ));
        match which {
            EntityLookup::Number(n) => q.push("o.number = ").push_bind(n),
            EntityLookup::Id(id) => q.push("o.id = ").push_bind(id),
        };
        q.push(" AND (");
        visible(&mut q, cx.principal(), "o", module)?;
        q.push(")");
        let row: Option<PgRow> = q.build().fetch_optional(&mut *c).await.map_err(db)?;
        row.as_ref().map(|r| person(r).map_err(db)).transpose()
    }
}
