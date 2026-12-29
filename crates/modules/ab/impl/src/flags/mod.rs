//! Flags, per-environment rules, the kill switch and the stale check (PRD-08 ABT-FR-31 to 34,
//! plan D7, D18). Targeting lives in `condition`, `audiences` and `layers`; SDK clients in
//! `clients`; the experiment's rule in `rules`.

mod attributes;
mod audiences;
pub(crate) mod binding;
pub(crate) mod clients;
pub(crate) mod condition;
pub(crate) mod layers;
pub(crate) mod payload;
pub(crate) mod publish;
pub(crate) mod rules;

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, Attribute, Audience, CreateAttribute, CreateAudience, CreateFlag, CreateLayer,
    CreateSdkClient, FLAG, FieldChange, Flag, FlagArchivedV1, FlagChange, FlagChangedV1,
    FlagCreatedV1, FlagEnvironmentState, FlagId, FlagKilledV1, FlagRule, FlagRuleKind, FlagStaleV1,
    FlagState, FlagType, FlagsService, KillFlag, Layer, ListFlags, ListSdkClients, MODULE,
    RestoreFlag, SdkClient, SetFlagRules, StopReason, UpdateFlag,
};
use wrapt_authz::{Action, Resource, Visibility, require};
use wrapt_core::id::UserId;
use wrapt_core::page::Page;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};

use crate::service::read::{Which, fetch};
use crate::service::{Service, denied, invalid, is_agent, unavailable};
use crate::settings::{ENVIRONMENTS, FLAG_WRITERS};

/// How many rules a flag has per environment at most.
const MAX_RULES: usize = 50;
const STALE_DAYS: &str = "30 days";

fn field(pointer: impl Into<String>, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// Whether `value` is a legal value of a flag of type `ty`.
pub(crate) fn value_matches(ty: FlagType, value: &Value) -> bool {
    match ty {
        FlagType::Boolean => value.is_boolean(),
        FlagType::String => value.is_string(),
        FlagType::Number => value.is_number(),
        FlagType::Json => !value.is_null(),
    }
}

/// A flag row as stored.
#[derive(Debug, Clone)]
pub(crate) struct FlagRow {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    visibility: String,
    acl_principals: Vec<Uuid>,
    data_class: Option<String>,
    pub(crate) slug: String,
    pub(crate) description: String,
    pub(crate) ty: FlagType,
    pub(crate) default_value: Value,
    pub(crate) owner_id: Option<Uuid>,
    pub(crate) state: FlagState,
    pub(crate) browser_visible: bool,
    created_at: Timestamp,
    updated_at: Timestamp,
    last_changed_at: Timestamp,
    archived_at: Option<Timestamp>,
    pub(crate) project_id: Option<Uuid>,
}

const FLAG_COLUMNS: &str = "id, number, version, visibility, acl_principals, data_class, key, \
    description, type, default_value, owner_id, state, browser_visible, created_at, updated_at, \
    last_changed_at, archived_at, project_id";

fn parse_enum<T: std::str::FromStr>(column: &str, value: &str) -> Result<T, AbError> {
    value
        .parse()
        .map_err(|_| unavailable(format!("bad {column}")))
}

impl FlagRow {
    fn from_pg(r: &sqlx::postgres::PgRow) -> Result<Self, AbError> {
        let e = unavailable;
        Ok(Self {
            id: r.try_get("id").map_err(e)?,
            number: r.try_get("number").map_err(e)?,
            version: r.try_get("version").map_err(e)?,
            visibility: r.try_get("visibility").map_err(e)?,
            acl_principals: r.try_get("acl_principals").map_err(e)?,
            data_class: r.try_get("data_class").map_err(e)?,
            slug: r.try_get("key").map_err(e)?,
            description: r.try_get("description").map_err(e)?,
            ty: parse_enum("type", &r.try_get::<String, _>("type").map_err(e)?)?,
            default_value: r.try_get("default_value").map_err(e)?,
            owner_id: r.try_get("owner_id").map_err(e)?,
            state: parse_enum("state", &r.try_get::<String, _>("state").map_err(e)?)?,
            browser_visible: r.try_get("browser_visible").map_err(e)?,
            created_at: r.try_get("created_at").map_err(e)?,
            updated_at: r.try_get("updated_at").map_err(e)?,
            last_changed_at: r.try_get("last_changed_at").map_err(e)?,
            archived_at: r.try_get("archived_at").map_err(e)?,
            project_id: r.try_get("project_id").map_err(e)?,
        })
    }

    pub(crate) fn key(&self) -> String {
        format!("{}-{}", FLAG.as_str(), self.number)
    }

    fn require(&self, cx: &Ctx, action: Action) -> Result<(), AbError> {
        // A flag of a project the caller does not reach (or where the module is off) is not
        // confirmed (ADR-0112).
        Service::check_visible(cx, self.project_id)?;
        let visibility =
            Visibility::parse(&self.visibility).ok_or_else(|| unavailable("visibility"))?;
        let data_class = self
            .data_class
            .as_deref()
            .map(str::parse)
            .transpose()
            .map_err(unavailable)?;
        require(
            cx.principal(),
            action,
            &Resource {
                id: self.id,
                module: MODULE,
                visibility,
                acl_principals: &self.acl_principals,
                data_class,
            },
        )
        .map_err(denied)
    }

    fn acl(&self) -> Result<AclSnapshot, AbError> {
        Ok(AclSnapshot {
            project_id: self.project_id,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: match self.visibility.as_str() {
                "org" => wrapt_events::Visibility::Org,
                "restricted" => wrapt_events::Visibility::Restricted,
                _ => return Err(unavailable("visibility")),
            },
            principals: self.acl_principals.clone(),
            data_class: self.data_class.clone(),
        })
    }
}

/// How a caller names a flag: `FF-12`, the slug or the id.
pub(crate) enum FlagWhich {
    Number(i64),
    Slug(String),
    Id(Uuid),
}

pub(crate) fn parse_flag(key: &str) -> Option<FlagWhich> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(FlagWhich::Id);
    }
    if let Some(n) = key.strip_prefix("FF-") {
        let number: i64 = n.parse().ok()?;
        return (number.to_string() == n && number > 0).then_some(FlagWhich::Number(number));
    }
    valid_slug(key).then(|| FlagWhich::Slug(key.to_owned()))
}

/// `^[a-z0-9][a-z0-9-]{1,63}$`, and not shaped like an id.
pub(crate) fn valid_slug(slug: &str) -> bool {
    let mut chars = slug.chars();
    (2..=64).contains(&slug.len())
        && chars
            .next()
            .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && Uuid::parse_str(slug).is_err()
}

pub(crate) async fn fetch_flag(
    tx: &mut Tx,
    which: &FlagWhich,
    lock: bool,
) -> Result<FlagRow, AbError> {
    let lock = if lock { " FOR UPDATE" } else { "" };
    let (clause, query) = match which {
        FlagWhich::Number(_) => ("number = $1", 0),
        FlagWhich::Slug(_) => ("key = $1", 1),
        FlagWhich::Id(_) => ("id = $1", 2),
    };
    let sql = format!(
        "SELECT {FLAG_COLUMNS} FROM experiments.flag WHERE {clause} AND deleted_at IS NULL{lock}"
    );
    let q = sqlx::query(sqlx::AssertSqlSafe(sql));
    let q = match (query, which) {
        (0, FlagWhich::Number(n)) => q.bind(*n),
        (1, FlagWhich::Slug(s)) => q.bind(s.clone()),
        (_, FlagWhich::Id(id)) => q.bind(*id),
        _ => return Err(AbError::NotFound),
    };
    let row = q
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(AbError::NotFound)?;
    FlagRow::from_pg(&row)
}

fn is_unique(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(sqlx::error::DatabaseError::code)
        .is_some_and(|c| c == "23505")
}

pub(crate) fn unique_or_unavailable(e: &sqlx::Error) -> AbError {
    if is_unique(e) {
        AbError::Conflict { existing: None }
    } else {
        unavailable(e)
    }
}

/// One stored rule.
#[derive(Debug, Clone)]
struct StoredRule {
    id: Uuid,
    environment: String,
    kind: FlagRuleKind,
    condition: Option<Value>,
    value: Option<Value>,
    coverage: Option<f64>,
    experiment: Option<String>,
}

impl StoredRule {
    fn dto(&self) -> FlagRule {
        FlagRule {
            id: self.id.to_string(),
            kind: self.kind,
            condition: self.condition.clone(),
            value: self.value.clone(),
            coverage: self.coverage,
            experiment: self.experiment.clone(),
        }
    }

    fn audit(&self) -> Value {
        json!({
            "kind": self.kind.as_str(), "condition": self.condition, "value": self.value,
            "coverage": self.coverage, "experiment": self.experiment,
        })
    }
}

async fn stored_rules(tx: &mut Tx, flag: Uuid) -> Result<Vec<StoredRule>, AbError> {
    let rows = sqlx::query(
        "SELECT r.id, r.environment, r.kind, r.condition, r.value, r.coverage::float8 AS coverage,
                'AB-' || e.number AS experiment
         FROM experiments.flag_rule r LEFT JOIN experiments.experiment e ON e.id = r.experiment_id
         WHERE r.flag_id = $1 ORDER BY r.environment, r.position",
    )
    .bind(flag)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(StoredRule {
                id: r.try_get("id").map_err(unavailable)?,
                environment: r.try_get("environment").map_err(unavailable)?,
                kind: parse_enum(
                    "kind",
                    &r.try_get::<String, _>("kind").map_err(unavailable)?,
                )?,
                condition: r.try_get("condition").map_err(unavailable)?,
                value: r.try_get("value").map_err(unavailable)?,
                coverage: r.try_get("coverage").map_err(unavailable)?,
                experiment: r.try_get("experiment").map_err(unavailable)?,
            })
        })
        .collect()
}

/// The kill state of one environment.
#[derive(Debug, Clone, Default)]
struct KillState {
    killed_at: Option<Timestamp>,
    killed_by: Option<Uuid>,
    value: Option<Value>,
    reason: Option<String>,
}

async fn kill_states(tx: &mut Tx, flag: Uuid) -> Result<BTreeMap<String, KillState>, AbError> {
    let rows = sqlx::query(
        "SELECT environment, killed_at, killed_by, kill_value, kill_reason
         FROM experiments.flag_environment WHERE flag_id = $1 AND killed_at IS NOT NULL",
    )
    .bind(flag)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok((
                r.try_get("environment").map_err(unavailable)?,
                KillState {
                    killed_at: r.try_get("killed_at").map_err(unavailable)?,
                    killed_by: r.try_get("killed_by").map_err(unavailable)?,
                    value: r.try_get("kill_value").map_err(unavailable)?,
                    reason: r.try_get("kill_reason").map_err(unavailable)?,
                },
            ))
        })
        .collect()
}

/// The audit snapshot of one environment.
fn env_snapshot(rules: &[StoredRule], env: &str, kill: Option<&KillState>) -> Value {
    json!({
        "rules": rules.iter().filter(|r| r.environment == env).map(StoredRule::audit).collect::<Vec<_>>(),
        "killed": kill.is_some(),
        "kill_value": kill.and_then(|k| k.value.clone()),
        "kill_reason": kill.and_then(|k| k.reason.clone()),
    })
}

impl Service {
    fn environments(&self) -> Vec<String> {
        self.deps.settings.get(&ENVIRONMENTS).0
    }

    /// The environment names in the order of the setting.
    pub(crate) fn check_environment(&self, pointer: &str, name: &str) -> Result<(), AbError> {
        if self.environments().iter().any(|e| e == name) {
            Ok(())
        } else {
            Err(invalid(pointer, "This environment is not configured."))
        }
    }

    async fn user_is_active(&self, id: Uuid) -> Result<bool, AbError> {
        let user = self
            .deps
            .identity
            .user(UserId::from_uuid(id))
            .await
            .map_err(unavailable)?;
        Ok(user.is_some_and(|u| u.status == wrapt_identity::UserStatus::Active && !u.is_system))
    }

    /// The property slugs of the experiments bound to a flag.
    async fn bound_properties(&self, tx: &mut Tx, flag: Uuid) -> Result<Vec<String>, AbError> {
        sqlx::query_scalar(
            "SELECT DISTINCT property_slug FROM experiments.experiment
             WHERE flag_id = $1 AND property_slug IS NOT NULL AND deleted_at IS NULL
             ORDER BY 1",
        )
        .bind(flag)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)
    }

    /// D18: who may change what `production` serves. Admins always; otherwise the users named
    /// for the property of a bound experiment in `ab.flag_writers` (`*` names users for every
    /// flag); a property without an entry, or a flag without a property, falls back to
    /// reviewers. Agents only propose (ABT-FR-33), and proposals arrive with group 6.
    pub(crate) fn may_write_production(&self, cx: &Ctx, properties: &[String]) -> bool {
        if is_agent(cx) {
            return false;
        }
        let p = cx.principal();
        if p.role == Role::Admin {
            return true;
        }
        let writers = self.deps.settings.get(&FLAG_WRITERS).0;
        let me = p.user_id.as_uuid();
        if writers.get("*").is_some_and(|list| list.contains(&me)) {
            return true;
        }
        if properties.is_empty() {
            return self.is_reviewer(p);
        }
        properties.iter().any(|slug| match writers.get(slug) {
            Some(list) => list.contains(&me),
            None => self.is_reviewer(p),
        })
    }

    async fn flag_dto(&self, tx: &mut Tx, row: &FlagRow) -> Result<Flag, AbError> {
        let rules = stored_rules(tx, row.id).await?;
        let kills = kill_states(tx, row.id).await?;
        let experiments: Vec<String> = sqlx::query_scalar(
            "SELECT 'AB-' || number FROM experiments.experiment
             WHERE flag_id = $1 AND deleted_at IS NULL ORDER BY number",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut names = self.environments();
        for r in &rules {
            if !names.contains(&r.environment) {
                names.push(r.environment.clone());
            }
        }
        let environments = names
            .into_iter()
            .map(|name| {
                let kill = kills.get(&name);
                let mut list: Vec<FlagRule> = Vec::new();
                if let Some(k) = kill {
                    list.push(FlagRule {
                        id: "kill".to_owned(),
                        kind: FlagRuleKind::Force,
                        condition: None,
                        value: Some(k.value.clone().unwrap_or_else(|| row.default_value.clone())),
                        coverage: None,
                        experiment: None,
                    });
                }
                list.extend(
                    rules
                        .iter()
                        .filter(|r| r.environment == name)
                        .map(StoredRule::dto),
                );
                FlagEnvironmentState {
                    killed: kill.is_some(),
                    killed_at: kill.and_then(|k| k.killed_at),
                    killed_by: kill.and_then(|k| k.killed_by).map(UserId::from_uuid),
                    kill_value: kill.and_then(|k| k.value.clone()),
                    kill_reason: kill.and_then(|k| k.reason.clone()),
                    rules: list,
                    environment: name,
                }
            })
            .collect();
        Ok(Flag {
            id: FlagId::from_uuid(row.id),
            key: row.key(),
            slug: row.slug.clone(),
            number: row.number,
            version: row.version,
            url: format!("/ab/flags/{}", row.key()),
            description: row.description.clone(),
            flag_type: row.ty,
            default_value: row.default_value.clone(),
            state: row.state,
            killed: !kills.is_empty(),
            browser_visible: row.browser_visible,
            owner_id: row.owner_id.map(UserId::from_uuid),
            experiments,
            environments,
            created_at: row.created_at,
            updated_at: row.updated_at,
            last_changed_at: row.last_changed_at,
            archived_at: row.archived_at,
            project: None,
            project_id: row.project_id,
        })
    }

    /// Reads a flag the caller may read.
    pub(crate) async fn get_flag_dto(&self, cx: &Ctx, key: &str) -> Result<Flag, AbError> {
        self.module_access(cx, Action::Read)?;
        let which = parse_flag(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let result = async {
            let row = fetch_flag(&mut tx, &which, false).await?;
            row.require(cx, Action::Read)?;
            self.flag_dto(&mut tx, &row).await
        }
        .await;
        tx.rollback().await.map_err(unavailable)?;
        let mut dto = result?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dto),
            |f| f.project_id,
            |f, p| f.project = p,
        )
        .await?;
        Ok(dto)
    }

    /// Opens a writing transaction on a flag: authorization first, then the lock and the
    /// version. Guests never write; agents name the version they overwrite.
    async fn lock_flag(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(Tx, FlagRow), AbError> {
        self.module_access(cx, Action::Write)?;
        let mut tx = self.begin_write(cx).await?;
        let row = self.lock_flag_in(&mut tx, cx, key, expected).await?;
        Ok((tx, row))
    }

    /// `lock_flag` in the caller's transaction (the `_tx` variants).
    async fn lock_flag_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<FlagRow, AbError> {
        self.module_access(cx, Action::Write)?;
        let which = parse_flag(key).ok_or(AbError::NotFound)?;
        let seen = fetch_flag(tx, &which, false).await?;
        seen.require(cx, Action::Read)
            .and_then(|()| seen.require(cx, Action::Write))?;
        // Decision 13: a change is decided against the flag's own project.
        self.authorize_in_project(cx, Action::Write, seen.project_id)
            .await?;
        if cx.principal().role == Role::Guest {
            return Err(AbError::Forbidden);
        }
        if is_agent(cx) && expected.is_none() {
            return Err(AbError::PreconditionRequired);
        }
        let row = fetch_flag(tx, &which, true).await?;
        if expected.is_some_and(|e| e != row.version) {
            return Err(AbError::VersionConflict {
                current: row.version,
            });
        }
        Ok(row)
    }

    async fn emit_flag<P: Serialize>(
        &self,
        tx: &mut Tx,
        kind: &str,
        row: &FlagRow,
        version: Version,
        payload: &P,
    ) -> Result<(), AbError> {
        let subject = Subject {
            reference: row.key().parse().map_err(unavailable)?,
            id: row.id,
            version: Some(version),
        };
        let mut facets = Map::new();
        facets.insert("state".into(), json!(row.state.as_str()));
        let draft = EventDraft::new(kind, subject, payload, row.acl()?)
            .map_err(unavailable)?
            .facets(facets);
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Bumps the flag's version and audit columns; `changed` also moves `last_changed_at` and
    /// re-arms the stale check.
    async fn touch_flag(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &FlagRow,
        changed: bool,
    ) -> Result<Version, AbError> {
        let version = row
            .version
            .next()
            .ok_or_else(|| unavailable("version exhausted"))?;
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.flag SET version = $2, updated_at = $3, updated_by = $4,
                updated_via = $5,
                last_changed_at = CASE WHEN $6 THEN $3 ELSE last_changed_at END,
                stale_notified_at = CASE WHEN $6 THEN NULL ELSE stale_notified_at END
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(version)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(&actor)
        .bind(changed)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(version)
    }

    #[allow(clippy::too_many_arguments)]
    async fn audit(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        flag: Uuid,
        environment: Option<&str>,
        before: &Value,
        after: &Value,
        reason: Option<&str>,
    ) -> Result<(), AbError> {
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO experiments.flag_change
                (id, flag_id, environment, before, after, changed_by, changed_via, reason, at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(flag)
        .bind(environment)
        .bind(before)
        .bind(after)
        .bind(cx.actor().user_id().as_uuid())
        .bind(&actor)
        .bind(reason)
        .bind(cx.now())
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    // ---- create ----------------------------------------------------------------------------

    /// Creates a flag in the caller's transaction (also the path of "create from the
    /// experiment"). Field errors are returned; nothing is written for them.
    pub(crate) async fn create_flag_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        input: &CreateFlag,
        pointer: &str,
        project_id: Option<Uuid>,
    ) -> Result<FlagRow, AbError> {
        let at = |name: &str| format!("{pointer}{name}");
        let mut errors = Vec::new();
        if !valid_slug(&input.key) {
            errors.push(field(
                at("/key"),
                "invalid_value",
                "Use 2 to 64 lower-case letters, digits and hyphens, starting with a letter or digit.",
            ));
        }
        if input.description.chars().count() > 1000 {
            errors.push(field(
                at("/description"),
                "invalid_value",
                "The description is at most 1000 characters.",
            ));
        }
        if !value_matches(input.flag_type, &input.default_value) {
            errors.push(field(
                at("/default_value"),
                "type_mismatch",
                "The default must be a value of the flag's type.",
            ));
        }
        let owner = input
            .owner_id
            .map_or_else(|| cx.actor().user_id().as_uuid(), |o| o.as_uuid());
        if input.owner_id.is_some() && !self.user_is_active(owner).await? {
            errors.push(field(
                at("/owner_id"),
                "invalid_value",
                "The owner must be an active user.",
            ));
        }
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        let taken: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM experiments.flag WHERE key = $1 AND deleted_at IS NULL",
        )
        .bind(&input.key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if let Some(n) = taken {
            return Err(AbError::Conflict {
                existing: Some(format!("{}-{n}", FLAG.as_str())),
            });
        }
        let id = Uuid::now_v7();
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                tx,
                NewEntity {
                    id,
                    prefix: FLAG,
                    title: input.key.clone(),
                    chip_state: Some(FlagState::Active.as_str().to_owned()),
                    acl: Acl::org(),
                },
                project_id,
            )
            .await
            .map_err(unavailable)?;
        let number = i64::try_from(key.number()).map_err(unavailable)?;
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        let user = cx.actor().user_id().as_uuid();
        sqlx::query(
            "INSERT INTO experiments.flag
                (id, number, created_at, updated_at, created_by, updated_by, created_via,
                 updated_via, key, description, type, default_value, owner_id, browser_visible,
                 last_changed_at, project_id)
             VALUES ($1, $2, $3, $3, $4, $4, $5, $5, $6, $7, $8, $9, $10, $11, $3, $12)",
        )
        .bind(id)
        .bind(number)
        .bind(cx.now())
        .bind(user)
        .bind(&actor)
        .bind(&input.key)
        .bind(&input.description)
        .bind(input.flag_type.as_str())
        .bind(&input.default_value)
        .bind(owner)
        .bind(input.browser_visible)
        .bind(project_id)
        .execute(&mut **tx)
        .await
        .map_err(|e| unique_or_unavailable(&e))?;
        let row = fetch_flag(tx, &FlagWhich::Id(id), false).await?;
        self.emit_flag(
            tx,
            "ab.flag.created",
            &row,
            row.version,
            &FlagCreatedV1 {
                number,
                key: input.key.clone(),
                flag_type: input.flag_type,
            },
        )
        .await?;
        self.payload_changed(tx, None).await?;
        Ok(row)
    }

    pub(crate) async fn create_flag_impl(
        &self,
        cx: &Ctx,
        input: CreateFlag,
        project: Option<&str>,
    ) -> Result<Flag, AbError> {
        self.module_access(cx, Action::Write)?;
        let project_id = self.write_project(cx, project).await?;
        self.authorize_in_project(cx, Action::Write, project_id)
            .await?;
        let mut tx = self.begin_write(cx).await?;
        let row = self
            .create_flag_in(&mut tx, cx, &input, "", project_id)
            .await?;
        let mut dto = self.flag_dto(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        self.attach(
            cx,
            std::slice::from_mut(&mut dto),
            |f| f.project_id,
            |f, p| f.project = p,
        )
        .await?;
        Ok(dto)
    }

    pub(crate) async fn list_flags_impl(
        &self,
        cx: &Ctx,
        filter: ListFlags,
        project: Option<&str>,
    ) -> Result<Page<Flag>, AbError> {
        self.module_access(cx, Action::Read)?;
        let (_, narrow) = self.resolve_read(cx, project).await?;
        let mut tx = self.begin(cx).await?;
        let result = async {
            let like = filter.q.as_deref().map(|q| {
                format!(
                    "%{}%",
                    q.replace('\\', "\\\\")
                        .replace('%', "\\%")
                        .replace('_', "\\_")
                )
            });
            let sql = format!(
                "SELECT {FLAG_COLUMNS} FROM experiments.flag
                 WHERE deleted_at IS NULL AND ($1::text IS NULL OR state = $1)
                   AND ($2::text IS NULL OR key ILIKE $2 OR description ILIKE $2)
                 ORDER BY number DESC LIMIT 500"
            );
            let rows = sqlx::query(sqlx::AssertSqlSafe(sql))
                .bind(filter.state.map(FlagState::as_str))
                .bind(like)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            let mut items = Vec::new();
            for r in &rows {
                let row = FlagRow::from_pg(r)?;
                if row.require(cx, Action::Read).is_ok()
                    && narrow.is_none_or(|n| row.project_id == Some(n))
                {
                    items.push(self.flag_dto(&mut tx, &row).await?);
                }
            }
            Ok(Page::new(items, None))
        }
        .await;
        tx.rollback().await.map_err(unavailable)?;
        let mut page = result?;
        self.attach(cx, &mut page.items, |f| f.project_id, |f, p| f.project = p)
            .await?;
        Ok(page)
    }

    // ---- update ----------------------------------------------------------------------------

    /// Whether any rule or bound experiment of the flag uses a PII attribute.
    async fn flag_uses_pii(&self, tx: &mut Tx, row: &FlagRow) -> Result<bool, AbError> {
        let catalogue = self.flag_catalogue(tx, row.id).await?;
        for r in stored_rules(tx, row.id).await? {
            if r.condition
                .as_ref()
                .is_some_and(|c| condition::uses_pii(c, &catalogue))
            {
                return Ok(true);
            }
        }
        let conditions: Vec<Option<Value>> = sqlx::query_scalar(
            "SELECT COALESCE(e.condition, a.condition)
             FROM experiments.experiment e LEFT JOIN experiments.audience a ON a.id = e.audience_id
             WHERE e.flag_id = $1 AND e.deleted_at IS NULL",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(conditions
            .iter()
            .flatten()
            .any(|c| condition::uses_pii(c, &catalogue)))
    }

    pub(crate) async fn update_flag_impl(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        let (mut tx, row) = self.lock_flag(cx, key, expected).await?;
        if row.state == FlagState::Archived {
            return Err(AbError::Conflict { existing: None });
        }
        let mut errors = Vec::new();
        if let Some(d) = &patch.description
            && d.chars().count() > 1000
        {
            errors.push(field(
                "/description",
                "invalid_value",
                "The description is at most 1000 characters.",
            ));
        }
        let default_changed = patch
            .default_value
            .as_ref()
            .is_some_and(|d| *d != row.default_value);
        let browser_changed = patch
            .browser_visible
            .is_some_and(|b| b != row.browser_visible);
        // What `production` serves changes with the default and with browser visibility.
        if default_changed || browser_changed {
            let properties = self.bound_properties(&mut tx, row.id).await?;
            if !self.may_write_production(cx, &properties) {
                return Err(AbError::Forbidden);
            }
        }
        if let Some(d) = &patch.default_value
            && !value_matches(row.ty, d)
        {
            errors.push(field(
                "/default_value",
                "type_mismatch",
                "The default must be a value of the flag's type.",
            ));
        }
        if browser_changed
            && patch.browser_visible == Some(true)
            && self.flag_uses_pii(&mut tx, &row).await?
        {
            errors.push(field(
                "/browser_visible",
                "pii_in_browser_payload",
                "A rule or experiment of this flag uses a personal-data attribute.",
            ));
        }
        if let Some(owner) = patch.owner_id
            && Some(owner.as_uuid()) != row.owner_id
            && !self.user_is_active(owner.as_uuid()).await?
        {
            errors.push(field(
                "/owner_id",
                "invalid_value",
                "The owner must be an active user.",
            ));
        }
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        let mut note = |name: &str, from: Value, to: Value| {
            if from != to {
                changes.insert(name.to_owned(), FieldChange { from, to });
            }
        };
        let description = patch
            .description
            .clone()
            .unwrap_or_else(|| row.description.clone());
        let default_value = patch
            .default_value
            .clone()
            .unwrap_or_else(|| row.default_value.clone());
        let browser_visible = patch.browser_visible.unwrap_or(row.browser_visible);
        let owner_id = patch.owner_id.map(|o| o.as_uuid()).or(row.owner_id);
        note("description", json!(row.description), json!(description));
        note(
            "default_value",
            row.default_value.clone(),
            default_value.clone(),
        );
        note(
            "browser_visible",
            json!(row.browser_visible),
            json!(browser_visible),
        );
        note("owner_id", json!(row.owner_id), json!(owner_id));
        if changes.is_empty() {
            tx.rollback().await.map_err(unavailable)?;
            return self.get_flag_dto(cx, key).await;
        }
        let prod = default_changed || browser_changed;
        sqlx::query(
            "UPDATE experiments.flag SET description = $2, default_value = $3,
                browser_visible = $4, owner_id = $5 WHERE id = $1",
        )
        .bind(row.id)
        .bind(&description)
        .bind(&default_value)
        .bind(browser_visible)
        .bind(owner_id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch_flag(&mut tx, cx, &row, prod).await?;
        if prod {
            let before = json!({
                "description": row.description, "default_value": row.default_value,
                "browser_visible": row.browser_visible, "owner_id": row.owner_id,
            });
            let after = json!({
                "description": description, "default_value": default_value,
                "browser_visible": browser_visible, "owner_id": owner_id,
            });
            self.audit(&mut tx, cx, row.id, None, &before, &after, None)
                .await?;
        }
        self.emit_flag(
            &mut tx,
            "ab.flag.changed",
            &row,
            version,
            &FlagChangedV1 {
                environment: None,
                changes,
            },
        )
        .await?;
        self.payload_changed(&mut tx, None).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_flag_dto(cx, key).await
    }

    // ---- rules -----------------------------------------------------------------------------

    pub(crate) async fn set_rules_impl(
        &self,
        cx: &Ctx,
        key: &str,
        environment: &str,
        input: SetFlagRules,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        let mut tx = self.begin_write(cx).await?;
        let (_, changed) = self
            .set_rules_tx(&mut tx, cx, key, environment, input, expected)
            .await?;
        if changed {
            tx.commit().await.map_err(unavailable)?;
        } else {
            tx.rollback().await.map_err(unavailable)?;
        }
        self.get_flag_dto(cx, key).await
    }

    /// `set_rules_impl` in the caller's transaction; returns the flag's version and whether the
    /// rules changed (an unchanged set writes nothing worth keeping: the public method rolls it
    /// back).
    pub(crate) async fn set_rules_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        environment: &str,
        input: SetFlagRules,
        expected: Option<Version>,
    ) -> Result<(Version, bool), AbError> {
        self.module_access(cx, Action::Write)?;
        self.check_environment("/environment", environment)?;
        let row = self.lock_flag_in(tx, cx, key, expected).await?;
        if row.state == FlagState::Archived {
            return Err(AbError::Conflict { existing: None });
        }
        if environment == "production" {
            let properties = self.bound_properties(tx, row.id).await?;
            if !self.may_write_production(cx, &properties) {
                return Err(AbError::Forbidden);
            }
        }
        let catalogue = self.flag_catalogue(tx, row.id).await?;
        let errors = rules::check_rules(&row, &input.rules, &catalogue);
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        let before_rules = stored_rules(tx, row.id).await?;
        let kills = kill_states(tx, row.id).await?;
        let before = env_snapshot(&before_rules, environment, kills.get(environment));
        rules::replace_hand_rules(tx, row.id, environment, &input.rules).await?;
        let after_rules = stored_rules(tx, row.id).await?;
        let after = env_snapshot(&after_rules, environment, kills.get(environment));
        if before == after {
            return Ok((row.version, false));
        }
        let version = self.touch_flag(tx, cx, &row, true).await?;
        self.audit(
            tx,
            cx,
            row.id,
            Some(environment),
            &before,
            &after,
            input.reason.as_deref(),
        )
        .await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "rules".to_owned(),
            FieldChange {
                from: before["rules"].clone(),
                to: after["rules"].clone(),
            },
        );
        self.emit_flag(
            tx,
            "ab.flag.changed",
            &row,
            version,
            &FlagChangedV1 {
                environment: Some(environment.to_owned()),
                changes,
            },
        )
        .await?;
        self.payload_changed(tx, None).await?;
        Ok((version, true))
    }

    // ---- kill, restore, archive -------------------------------------------------------------

    /// Reviewers and admins only; an agent never kills.
    fn kill_access(&self, cx: &Ctx) -> Result<(), AbError> {
        if is_agent(cx) || !self.is_reviewer(cx.principal()) {
            Err(AbError::Forbidden)
        } else {
            Ok(())
        }
    }

    pub(crate) async fn kill_impl(
        &self,
        cx: &Ctx,
        key: &str,
        input: KillFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        let mut tx = self.begin_write(cx).await?;
        self.kill_tx(&mut tx, cx, key, input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_flag_dto(cx, key).await
    }

    /// `kill_impl` in the caller's transaction; returns the new version.
    pub(crate) async fn kill_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: KillFlag,
        expected: Option<Version>,
    ) -> Result<Version, AbError> {
        self.module_access(cx, Action::Write)?;
        self.kill_access(cx)?;
        self.check_environment("/environment", &input.environment)?;
        let reason = input.reason.trim().to_owned();
        if reason.is_empty() || reason.chars().count() > 500 {
            return Err(invalid("/reason", "Give a reason of 1 to 500 characters."));
        }
        let row = self.lock_flag_in(tx, cx, key, expected).await?;
        if row.state == FlagState::Archived {
            return Err(AbError::Conflict { existing: None });
        }
        if let Some(v) = &input.value
            && !value_matches(row.ty, v)
        {
            return Err(AbError::Invalid(vec![field(
                "/value",
                "type_mismatch",
                "The safe value must be of the flag's type.",
            )]));
        }
        let kills = kill_states(tx, row.id).await?;
        if kills.contains_key(&input.environment) {
            return Err(AbError::Conflict { existing: None });
        }
        let value = input
            .value
            .clone()
            .unwrap_or_else(|| row.default_value.clone());
        let before_rules = stored_rules(tx, row.id).await?;
        let before = env_snapshot(&before_rules, &input.environment, None);
        sqlx::query(
            "INSERT INTO experiments.flag_environment
                (flag_id, environment, killed_at, killed_by, kill_value, kill_reason)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT (flag_id, environment) DO UPDATE SET killed_at = EXCLUDED.killed_at,
                killed_by = EXCLUDED.killed_by, kill_value = EXCLUDED.kill_value,
                kill_reason = EXCLUDED.kill_reason",
        )
        .bind(row.id)
        .bind(&input.environment)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(&value)
        .bind(&reason)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        // Only the experiments bound in THIS environment stop, in this transaction.
        let running: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM experiments.experiment
             WHERE flag_id = $1 AND environment = $2 AND status = 'running' AND deleted_at IS NULL
             ORDER BY number FOR UPDATE",
        )
        .bind(row.id)
        .bind(&input.environment)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut stopped = Vec::new();
        for id in running {
            let mut experiment = fetch(tx, &Which::Id(id), true).await?;
            self.do_stop(
                tx,
                cx,
                &mut experiment,
                StopReason::Business,
                Some(format!("Flag {} killed: {reason}", row.key())),
            )
            .await?;
            stopped.push(experiment.key());
        }
        let after = json!({
            "rules": before["rules"].clone(), "killed": true,
            "kill_value": value, "kill_reason": reason,
        });
        let version = self.touch_flag(tx, cx, &row, true).await?;
        self.audit(
            tx,
            cx,
            row.id,
            Some(&input.environment),
            &before,
            &after,
            Some(&reason),
        )
        .await?;
        self.emit_flag(
            tx,
            "ab.flag.killed",
            &row,
            version,
            &FlagKilledV1 {
                environment: input.environment.clone(),
                reason,
                stopped_experiments: stopped,
            },
        )
        .await?;
        self.payload_changed(tx, None).await?;
        Ok(version)
    }

    pub(crate) async fn restore_impl(
        &self,
        cx: &Ctx,
        key: &str,
        input: RestoreFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        let mut tx = self.begin_write(cx).await?;
        self.restore_tx(&mut tx, cx, key, input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_flag_dto(cx, key).await
    }

    /// `restore_impl` in the caller's transaction; returns the new version.
    pub(crate) async fn restore_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: RestoreFlag,
        expected: Option<Version>,
    ) -> Result<Version, AbError> {
        self.module_access(cx, Action::Write)?;
        self.kill_access(cx)?;
        self.check_environment("/environment", &input.environment)?;
        let row = self.lock_flag_in(tx, cx, key, expected).await?;
        let kills = kill_states(tx, row.id).await?;
        let Some(kill) = kills.get(&input.environment) else {
            return Err(AbError::Conflict { existing: None });
        };
        let rules_now = stored_rules(tx, row.id).await?;
        let before = env_snapshot(&rules_now, &input.environment, Some(kill));
        let after = env_snapshot(&rules_now, &input.environment, None);
        sqlx::query(
            "UPDATE experiments.flag_environment SET killed_at = NULL, killed_by = NULL,
                kill_value = NULL, kill_reason = NULL WHERE flag_id = $1 AND environment = $2",
        )
        .bind(row.id)
        .bind(&input.environment)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch_flag(tx, cx, &row, true).await?;
        self.audit(
            tx,
            cx,
            row.id,
            Some(&input.environment),
            &before,
            &after,
            None,
        )
        .await?;
        let mut changes = BTreeMap::new();
        changes.insert(
            "killed".to_owned(),
            FieldChange {
                from: json!(true),
                to: json!(false),
            },
        );
        self.emit_flag(
            tx,
            "ab.flag.changed",
            &row,
            version,
            &FlagChangedV1 {
                environment: Some(input.environment.clone()),
                changes,
            },
        )
        .await?;
        self.payload_changed(tx, None).await?;
        Ok(version)
    }

    pub(crate) async fn archive_impl(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        let (mut tx, row) = self.lock_flag(cx, key, expected).await?;
        let owner = row.owner_id == Some(cx.principal().user_id.as_uuid());
        if is_agent(cx) || !(owner || self.is_reviewer(cx.principal())) {
            return Err(AbError::Forbidden);
        }
        if row.state == FlagState::Archived {
            return Err(AbError::Conflict { existing: None });
        }
        let running: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM experiments.experiment
             WHERE flag_id = $1 AND status = 'running' AND deleted_at IS NULL
             ORDER BY number LIMIT 1",
        )
        .bind(row.id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if let Some(n) = running {
            return Err(AbError::Conflict {
                existing: Some(format!("AB-{n}")),
            });
        }
        sqlx::query(
            "UPDATE experiments.flag SET state = 'archived', archived_at = $2 WHERE id = $1",
        )
        .bind(row.id)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch_flag(&mut tx, cx, &row, true).await?;
        self.audit(
            &mut tx,
            cx,
            row.id,
            None,
            &json!({"state": "active"}),
            &json!({"state": "archived"}),
            None,
        )
        .await?;
        self.deps
            .graph
            .update_entity(
                &mut tx,
                row.id,
                EntityMetaPatch {
                    title: None,
                    chip_state: Some(Some(FlagState::Archived.as_str().to_owned())),
                    acl: None,
                },
            )
            .await
            .map_err(unavailable)?;
        let mut archived = row.clone();
        archived.state = FlagState::Archived;
        self.emit_flag(
            &mut tx,
            "ab.flag.archived",
            &archived,
            version,
            &FlagArchivedV1 {},
        )
        .await?;
        self.payload_changed(&mut tx, None).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_flag_dto(cx, key).await
    }

    pub(crate) async fn changes_impl(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Vec<FlagChange>, AbError> {
        self.module_access(cx, Action::Read)?;
        let which = parse_flag(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let result = async {
            let row = fetch_flag(&mut tx, &which, false).await?;
            row.require(cx, Action::Read)?;
            let rows = sqlx::query(
                "SELECT id, environment, before, after, changed_by, reason, at
                 FROM experiments.flag_change WHERE flag_id = $1
                 ORDER BY at DESC, id DESC LIMIT 500",
            )
            .bind(row.id)
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?;
            rows.iter()
                .map(|r| {
                    Ok(FlagChange {
                        id: r.try_get("id").map_err(unavailable)?,
                        environment: r.try_get("environment").map_err(unavailable)?,
                        before: r.try_get("before").map_err(unavailable)?,
                        after: r.try_get("after").map_err(unavailable)?,
                        changed_by: UserId::from_uuid(
                            r.try_get("changed_by").map_err(unavailable)?,
                        ),
                        reason: r.try_get("reason").map_err(unavailable)?,
                        at: r.try_get("at").map_err(unavailable)?,
                    })
                })
                .collect()
        }
        .await;
        tx.rollback().await.map_err(unavailable)?;
        result
    }

    // ---- the stale check -----------------------------------------------------------------

    /// The `ab.flag_stale_check` job: flags that serve everyone or have not changed for 30
    /// days, without a running experiment, raise `ab.flag.stale` once. A change re-arms it.
    pub(crate) async fn run_flag_stale(&self, cx: &Ctx) -> Result<u32, AbError> {
        let mut tx = self.begin_write(cx).await?;
        let sql = format!(
            "SELECT f.id, f.number,
                (SELECT r.environment FROM experiments.flag_rule r
                  WHERE r.flag_id = f.id AND (r.condition IS NULL OR r.condition = '{{}}'::jsonb)
                    AND (r.kind = 'force' OR (r.kind = 'rollout' AND r.coverage = 1))
                  ORDER BY r.environment, r.position LIMIT 1) AS everyone,
                f.last_changed_at <= $1 - interval '{STALE_DAYS}' AS untouched
             FROM experiments.flag f
             WHERE f.state = 'active' AND f.deleted_at IS NULL AND f.stale_notified_at IS NULL
               AND NOT EXISTS (SELECT 1 FROM experiments.experiment e
                               WHERE e.flag_id = f.id AND e.status = 'running'
                                 AND e.deleted_at IS NULL)
             ORDER BY f.number"
        );
        let candidates: Vec<(Uuid, Option<String>, bool)> = sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(cx.now())
            .fetch_all(&mut *tx)
            .await
            .map_err(unavailable)?
            .iter()
            .map(|r| {
                Ok((
                    r.try_get(0).map_err(unavailable)?,
                    r.try_get(2).map_err(unavailable)?,
                    r.try_get(3).map_err(unavailable)?,
                ))
            })
            .collect::<Result<_, AbError>>()?;
        tx.rollback().await.map_err(unavailable)?;
        let mut raised = 0;
        for (id, everyone, untouched) in candidates {
            if everyone.is_none() && !untouched {
                continue;
            }
            let mut tx = self.begin_write(cx).await?;
            let Ok(row) = fetch_flag(&mut tx, &FlagWhich::Id(id), true).await else {
                tx.rollback().await.map_err(unavailable)?;
                continue;
            };
            let fresh: Option<bool> = sqlx::query_scalar(
                "SELECT stale_notified_at IS NULL FROM experiments.flag WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
            if fresh != Some(true) || row.state != FlagState::Active {
                tx.rollback().await.map_err(unavailable)?;
                continue;
            }
            let recipients = match row.owner_id {
                Some(owner) => vec![owner],
                None => self.reviewer_group().await?,
            };
            sqlx::query("UPDATE experiments.flag SET stale_notified_at = $2 WHERE id = $1")
                .bind(id)
                .bind(cx.now())
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            let reason = if everyone.is_some() {
                "at_100_percent"
            } else {
                "untouched_30_days"
            };
            self.emit_flag(
                &mut tx,
                "ab.flag.stale",
                &row,
                row.version,
                &FlagStaleV1 {
                    reason: reason.to_owned(),
                    environment: everyone,
                    recipients,
                },
            )
            .await?;
            tx.commit().await.map_err(unavailable)?;
            raised += 1;
        }
        Ok(raised)
    }
}

#[async_trait]
impl FlagsService for Service {
    async fn create_flag(&self, cx: &Ctx, input: CreateFlag) -> Result<Flag, AbError> {
        self.create_flag_impl(cx, input, None).await
    }
    async fn get_flag(&self, cx: &Ctx, key: &str) -> Result<Flag, AbError> {
        self.get_flag_dto(cx, key).await
    }
    async fn list_flags(&self, cx: &Ctx, filter: ListFlags) -> Result<Page<Flag>, AbError> {
        self.list_flags_impl(cx, filter, None).await
    }
    async fn update_flag(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        self.update_flag_impl(cx, key, patch, expected).await
    }
    async fn set_flag_rules(
        &self,
        cx: &Ctx,
        key: &str,
        environment: &str,
        input: SetFlagRules,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        self.set_rules_impl(cx, key, environment, input, expected)
            .await
    }
    async fn kill_flag(
        &self,
        cx: &Ctx,
        key: &str,
        input: KillFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        self.kill_impl(cx, key, input, expected).await
    }
    async fn restore_flag(
        &self,
        cx: &Ctx,
        key: &str,
        input: RestoreFlag,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        self.restore_impl(cx, key, input, expected).await
    }
    async fn archive_flag(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Flag, AbError> {
        self.archive_impl(cx, key, expected).await
    }
    async fn flag_changes(&self, cx: &Ctx, key: &str) -> Result<Vec<FlagChange>, AbError> {
        self.changes_impl(cx, key).await
    }
    async fn create_audience(&self, cx: &Ctx, input: CreateAudience) -> Result<Audience, AbError> {
        self.create_audience_impl(cx, input).await
    }
    async fn list_audiences(
        &self,
        cx: &Ctx,
        property: Option<&str>,
    ) -> Result<Page<Audience>, AbError> {
        self.list_audiences_impl(cx, property).await
    }
    async fn create_attribute(
        &self,
        cx: &Ctx,
        input: CreateAttribute,
    ) -> Result<Attribute, AbError> {
        self.create_attribute_impl(cx, input).await
    }
    async fn list_attributes(&self, cx: &Ctx, property: &str) -> Result<Page<Attribute>, AbError> {
        self.list_attributes_impl(cx, property).await
    }
    async fn create_layer(&self, cx: &Ctx, input: CreateLayer) -> Result<Layer, AbError> {
        self.create_layer_impl(cx, input, None).await
    }
    async fn list_layers(&self, cx: &Ctx, property: Option<&str>) -> Result<Page<Layer>, AbError> {
        self.list_layers_impl(cx, property, None).await
    }
    async fn create_sdk_client(
        &self,
        cx: &Ctx,
        input: CreateSdkClient,
    ) -> Result<SdkClient, AbError> {
        self.create_client_impl(cx, input).await
    }
    async fn revoke_sdk_client(&self, cx: &Ctx, client_key: &str) -> Result<SdkClient, AbError> {
        self.revoke_client_impl(cx, client_key).await
    }
    async fn list_sdk_clients(
        &self,
        cx: &Ctx,
        filter: ListSdkClients,
    ) -> Result<Page<SdkClient>, AbError> {
        self.list_clients_impl(cx, filter).await
    }
}
