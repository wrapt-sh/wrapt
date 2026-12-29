//! Creating and updating an experiment (PRD-08 5.1, 5.3, 5.4, ABT-FR-12, ABT-FR-15, ABT-FR-16).
//!
//! The rules are checked on the whole resulting state, so a patch that changes the unit also
//! re-checks the metrics already attached. Other modules (Tasks, the catalog, the property
//! directory, Identity) are called before the transaction starts.

use std::collections::BTreeMap;

use serde::Serialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AnalysisMode, CreateExperiment, Delivery, EXPERIMENT, Experiment, ExperimentCreatedV1,
    ExperimentPhaseStartedV1, ExperimentStatus, ExperimentUnit, ExperimentUpdatedV1, FieldChange,
    MetricCapping, MetricDirection, MetricRole, NewMetric, NewVariant, ResultsMode, Surface,
    UpdateExperiment,
};
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_events::{AclSnapshot, EventDraft, Subject};
use wrapt_graph::{Acl, EntityMetaPatch, NewEntity};
use wrapt_identity::UserStatus;
use wrapt_tasks_api::{TaskStatus, TasksError};

use super::read::{Row, fetch, metrics_of, parse_key, starts_after_of, variants_of};
use super::{Service, invalid, is_agent, unavailable};
use crate::settings::DEFAULTS;

/// Weights sum to one within this tolerance.
const WEIGHT_EPS: f64 = 1e-9;

/// What a non-guardrail metric row stores in the not-null `ni_margin` column; it is never read.
const DEFAULT_NI_MARGIN: f64 = 0.02;

fn field(pointer: impl Into<String>, message: &str) -> FieldError {
    FieldError::new(pointer, "invalid_value", message)
}

/// A metric after resolution: what the row stores.
#[derive(Debug, Clone, PartialEq)]
struct Resolved {
    key: Option<String>,
    version: Option<i64>,
    name: String,
    unit: Option<String>,
    metric_type: Option<String>,
    role: MetricRole,
    direction: MetricDirection,
    free_text: bool,
    /// The stored margin; set for guardrails only.
    ni_margin: Option<f64>,
    capping: Option<MetricCapping>,
}

impl Resolved {
    fn summary(&self) -> Value {
        json!({
            "key": self.key, "version": self.version, "name": self.name,
            "role": self.role.as_str(), "direction": self.direction.as_str(),
            "free_text": self.free_text,
            "ni_margin": self.ni_margin, "capping": self.capping,
        })
    }
}

/// The editable scalar state of an experiment.
#[derive(Debug, Clone)]
pub(super) struct Fields {
    title: String,
    hypothesis: String,
    owner_id: Uuid,
    surface: Surface,
    unit_type: ExperimentUnit,
    delivery: Option<Delivery>,
    property: Option<(i64, String)>,
    results_mode: ResultsMode,
    analysis_mode: AnalysisMode,
    audience_id: Option<Uuid>,
    condition: Option<Value>,
    coverage: f64,
    planned_units_per_arm: Option<i64>,
    mde_rel: Option<f64>,
    alpha: f64,
    power: f64,
    max_duration_days: i64,
    cuped: bool,
    auto_stop_on_breach: bool,
    sticky_bucketing: bool,
    start_at: Option<Timestamp>,
    end_at: Option<Timestamp>,
    overlap_ok: bool,
    price_change: bool,
}

impl Fields {
    fn from_row(r: &Row) -> Self {
        Self {
            title: r.title.clone(),
            hypothesis: r.hypothesis.clone(),
            owner_id: r.owner_id,
            surface: r.surface,
            unit_type: r.unit_type,
            delivery: r.delivery,
            property: r.property_id.zip(r.property_slug.clone()),
            results_mode: r.results_mode,
            analysis_mode: r.analysis_mode,
            audience_id: r.audience_id,
            condition: r.condition.clone(),
            coverage: r.coverage,
            planned_units_per_arm: r.planned_units_per_arm,
            mde_rel: r.mde_rel,
            alpha: r.alpha,
            power: r.power,
            max_duration_days: r.max_duration_days,
            cuped: r.cuped,
            auto_stop_on_breach: r.auto_stop_on_breach,
            sticky_bucketing: r.sticky_bucketing,
            start_at: r.start_at,
            end_at: r.planned_end_at,
            overlap_ok: r.overlap_ok,
            price_change: r.price_change,
        }
    }
}

/// The unit an experiment randomizes by when none is given (ABT-FR-12).
fn default_unit(surface: Surface) -> ExperimentUnit {
    match surface {
        Surface::Web => ExperimentUnit::Visitor,
        Surface::Product => ExperimentUnit::User,
    }
}

fn in_open_unit(x: f64) -> bool {
    x > 0.0 && x < 1.0
}

/// Rules on the scalar fields.
fn check_fields(f: &Fields, errors: &mut Vec<FieldError>) {
    let title = f.title.trim();
    if title.is_empty() || title.chars().count() > 200 {
        errors.push(field("/title", "The title must be 1 to 200 characters."));
    }
    if f.hypothesis.chars().count() > 5000 {
        errors.push(field(
            "/hypothesis",
            "The hypothesis is at most 5000 characters.",
        ));
    }
    if f.unit_type == ExperimentUnit::Visitor && f.surface != Surface::Web {
        errors.push(field(
            "/unit_type",
            "The visitor unit is only for web experiments; use user or account.",
        ));
    }
    if !(0.0..=1.0).contains(&f.coverage) {
        errors.push(field("/coverage", "Coverage is between 0 and 1."));
    }
    if !in_open_unit(f.alpha) {
        errors.push(field("/alpha", "Alpha is above 0 and below 1."));
    }
    if !in_open_unit(f.power) {
        errors.push(field("/power", "Power is above 0 and below 1."));
    }
    if f.mde_rel.is_some_and(|m| !(m.is_finite() && m > 0.0)) {
        errors.push(field(
            "/mde_rel",
            "The minimum detectable effect is above 0.",
        ));
    }
    if f.planned_units_per_arm.is_some_and(|n| n <= 0) {
        errors.push(field(
            "/planned_units_per_arm",
            "Planned units are above 0.",
        ));
    }
    if !(1..=365).contains(&f.max_duration_days) {
        errors.push(field(
            "/max_duration_days",
            "The duration is 1 to 365 days.",
        ));
    }
    if f.audience_id.is_some() && f.condition.is_some() {
        errors.push(field(
            "/audience_id",
            "Use a saved audience or an inline condition, not both.",
        ));
    }
    if f.condition.as_ref().is_some_and(|c| !c.is_object()) {
        errors.push(field("/condition", "The condition must be a JSON object."));
    }
}

/// 2 to 4 arms, keys A to D, control A, weights summing to 1.
fn check_variants(variants: &[NewVariant], errors: &mut Vec<FieldError>) {
    if !(2..=4).contains(&variants.len()) {
        errors.push(field("/variants", "An experiment has 2 to 4 variants."));
    }
    for (i, v) in variants.iter().enumerate() {
        if !matches!(v.key.as_str(), "A" | "B" | "C" | "D") {
            errors.push(field(
                format!("/variants/{i}/key"),
                "Variant keys are A to D.",
            ));
        }
        let name = v.name.trim();
        if name.is_empty() || name.chars().count() > 100 {
            errors.push(field(
                format!("/variants/{i}/name"),
                "The name must be 1 to 100 characters.",
            ));
        }
        if !(v.weight.is_finite() && (0.0..=1.0).contains(&v.weight)) {
            errors.push(field(
                format!("/variants/{i}/weight"),
                "A weight is between 0 and 1.",
            ));
        }
    }
    let mut keys: Vec<&str> = variants.iter().map(|v| v.key.as_str()).collect();
    keys.sort_unstable();
    let before = keys.len();
    keys.dedup();
    if keys.len() != before {
        errors.push(field("/variants", "Variant keys must be unique."));
    }
    if !variants.iter().any(|v| v.key == "A") {
        errors.push(field(
            "/variants",
            "Variant A is the control and must be present.",
        ));
    }
    let sum: f64 = variants.iter().map(|v| v.weight).sum();
    if (sum - 1.0).abs() > WEIGHT_EPS {
        errors.push(field("/variants", "The weights must sum to 1."));
    }
}

/// Metric rules that need the final unit and mode.
fn check_metrics(metrics: &[Resolved], f: &Fields, errors: &mut Vec<FieldError>) {
    for (i, m) in metrics.iter().enumerate() {
        if m.free_text {
            if f.results_mode != ResultsMode::Manual {
                errors.push(field(
                    format!("/metrics/{i}/name"),
                    "Free-text metrics are allowed only when results are entered manually.",
                ));
            }
            continue;
        }
        let unit = m.unit.as_deref().unwrap_or_default();
        if unit != f.unit_type.as_str() && m.metric_type.as_deref() != Some("ratio") {
            errors.push(field(
                format!("/metrics/{i}/key"),
                &format!(
                    "The metric is measured per {unit}, but the experiment randomizes by {}.",
                    f.unit_type
                ),
            ));
        }
    }
    if metrics
        .iter()
        .filter(|m| m.role == MetricRole::Primary)
        .count()
        > 1
    {
        errors.push(field(
            "/metrics",
            "An experiment has at most one primary metric.",
        ));
    }
}

fn variant_summary(v: &NewVariant) -> Value {
    json!({"key": v.key, "name": v.name.trim(), "description": v.description, "weight": v.weight})
}

fn sorted(variants: &[NewVariant]) -> Vec<NewVariant> {
    let mut v = variants.to_vec();
    v.sort_by(|a, b| a.key.cmp(&b.key));
    v
}

fn track<T: Serialize>(
    changes: &mut BTreeMap<String, FieldChange>,
    name: &str,
    from: &T,
    to: &T,
) -> Result<(), AbError> {
    let from = serde_json::to_value(from).map_err(unavailable)?;
    let to = serde_json::to_value(to).map_err(unavailable)?;
    if from != to {
        changes.insert(name.to_owned(), FieldChange { from, to });
    }
    Ok(())
}

fn acl_snapshot(r: &Row) -> Result<AclSnapshot, AbError> {
    Ok(AclSnapshot {
        project_id: r.project_id,
        also_projects: Vec::new(),
        shared_projects: Vec::new(),
        contacts: Vec::new(),
        besides_contacts: None,
        data_classes: Vec::new(),
        visibility: match r.visibility.as_str() {
            "org" => wrapt_events::Visibility::Org,
            "restricted" => wrapt_events::Visibility::Restricted,
            _ => return Err(unavailable("visibility")),
        },
        principals: r.acl_principals.clone(),
        data_class: r.data_class.clone(),
    })
}

impl Service {
    /// Emits `kind` for an experiment in the caller's transaction.
    pub(super) async fn emit<P: Serialize>(
        &self,
        tx: &mut Tx,
        kind: &str,
        row: &Row,
        version: Version,
        payload: &P,
    ) -> Result<(), AbError> {
        let subject = Subject {
            reference: row.key().parse().map_err(unavailable)?,
            id: row.id,
            version: Some(version),
        };
        let mut facets = Map::new();
        facets.insert("status".into(), json!(row.status.as_str()));
        facets.insert("owner_id".into(), json!(row.owner_id));
        facets.insert("origin_task".into(), json!(row.origin_task_key));
        let draft = EventDraft::new(kind, subject, payload, acl_snapshot(row)?)
            .map_err(unavailable)?
            .facets(facets);
        self.deps
            .events
            .emit(tx, draft)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// An active user the experiment may be owned by.
    async fn check_owner(&self, id: Uuid, errors: &mut Vec<FieldError>) -> Result<(), AbError> {
        let user = self
            .deps
            .identity
            .user(wrapt_core::id::UserId::from_uuid(id))
            .await
            .map_err(unavailable)?;
        if !user.is_some_and(|u| u.status == UserStatus::Active && !u.is_system) {
            errors.push(field("/owner_id", "The owner must be an active user."));
        }
        Ok(())
    }

    /// The property an experiment names; it must belong to the experiment's project
    /// (`ab.property_in_other_project`, ADR-0112 decision 2).
    async fn lookup_property(
        &self,
        cx: &Ctx,
        reference: &str,
        project: Option<Uuid>,
        errors: &mut Vec<FieldError>,
    ) -> Result<Option<(i64, String)>, AbError> {
        match self.deps.properties.get(cx, reference).await? {
            Some(p) if !Self::same_project(cx, p.project_id, project) => {
                errors.push(FieldError::new(
                    "/property",
                    "ab.property_in_other_project",
                    "The property belongs to another project.",
                ));
                Ok(None)
            }
            Some(p) => Ok(Some((p.id, p.slug))),
            None => {
                errors.push(field("/property", "The property does not exist."));
                Ok(None)
            }
        }
    }

    /// C2: the origin task, with the PRD's wording for a suggested or closed task.
    async fn check_origin(
        &self,
        cx: &Ctx,
        key: Option<&str>,
        errors: &mut Vec<FieldError>,
    ) -> Result<Option<wrapt_tasks_api::OriginTask>, AbError> {
        let Some(key) = key.map(str::trim).filter(|k| !k.is_empty()) else {
            errors.push(field(
                "/origin_task",
                "Choose the task that proposes this test.",
            ));
            return Ok(None);
        };
        let tasks = self.tasks()?;
        match tasks.validate_origin(cx, key).await {
            Ok(origin) => Ok(Some(origin)),
            Err(TasksError::NotFound | TasksError::Forbidden) => {
                errors.push(field("/origin_task", "The task was not found."));
                Ok(None)
            }
            Err(TasksError::Invalid(_)) => {
                let suggested = matches!(
                    tasks.get(cx, key).await,
                    Ok(t) if t.status == TaskStatus::Suggested
                );
                errors.push(field(
                    "/origin_task",
                    if suggested {
                        "Accept the suggestion first."
                    } else {
                        "The task is closed."
                    },
                ));
                Ok(None)
            }
            Err(e) => Err(unavailable(format!("tasks: {e}"))),
        }
    }

    /// The margin and capping rules (ABT-FR-15, ABT-FR-19). Capping is refused on a free-text
    /// metric, which has no query to cap.
    fn check_margin_and_cap(i: usize, m: &NewMetric, errors: &mut Vec<FieldError>) {
        if let Some(margin) = m.ni_margin {
            if m.role != MetricRole::Guardrail {
                errors.push(field(
                    format!("/metrics/{i}/ni_margin"),
                    "A margin applies to guardrail metrics only.",
                ));
            } else if !(margin.is_finite() && (0.0..1.0).contains(&margin)) {
                errors.push(field(
                    format!("/metrics/{i}/ni_margin"),
                    "The margin must be at least 0 and below 1 (relative).",
                ));
            }
        }
        if let Some(cap) = m.capping {
            let message = match cap {
                _ if m.key.is_none() => Some("Capping applies to catalog metrics only."),
                MetricCapping::Percentile(p) if !(p.is_finite() && p > 0.0 && p <= 100.0) => {
                    Some("The percentile must be above 0 and at most 100.")
                }
                MetricCapping::Value(v) if !(v.is_finite() && v > 0.0) => {
                    Some("The cap value must be a number above 0.")
                }
                _ => None,
            };
            if let Some(message) = message {
                errors.push(field(format!("/metrics/{i}/capping"), message));
            }
        }
    }

    /// Resolves metric inputs through the catalog (C3) or as free text.
    async fn resolve_metrics(
        &self,
        cx: &Ctx,
        metrics: &[NewMetric],
        mode: ResultsMode,
        errors: &mut Vec<FieldError>,
    ) -> Result<Vec<Resolved>, AbError> {
        let mut out = Vec::new();
        let default_margin = self.deps.settings.get(&DEFAULTS).ni_margin;
        for (i, m) in metrics.iter().enumerate() {
            let before = out.len();
            let errors_before = errors.len();
            Self::check_margin_and_cap(i, m, errors);
            match (&m.key, &m.name) {
                (Some(key), None) => {
                    let Some(version) = m.version else {
                        errors.push(field(
                            format!("/metrics/{i}/version"),
                            "Pin a catalog version.",
                        ));
                        continue;
                    };
                    match self.deps.metrics.metric(cx, key, version).await {
                        Ok(info) => out.push(Resolved {
                            key: Some(info.key),
                            version: Some(info.version),
                            name: info.name,
                            unit: Some(info.unit),
                            metric_type: Some(info.metric_type),
                            role: m.role,
                            direction: m.direction.unwrap_or(info.direction),
                            free_text: false,
                            ni_margin: None,
                            capping: m.capping,
                        }),
                        Err(AbError::NotFound) => errors.push(field(
                            format!("/metrics/{i}/key"),
                            "The metric does not exist in the catalog at that version.",
                        )),
                        Err(e) => return Err(e),
                    }
                }
                (None, Some(name)) => {
                    let name = name.trim();
                    if mode != ResultsMode::Manual {
                        errors.push(field(
                            format!("/metrics/{i}/name"),
                            "Free-text metrics are allowed only when results are entered manually.",
                        ));
                    } else if name.is_empty() || name.chars().count() > 200 {
                        errors.push(field(
                            format!("/metrics/{i}/name"),
                            "The name must be 1 to 200 characters.",
                        ));
                    } else {
                        out.push(Resolved {
                            key: None,
                            version: None,
                            name: name.to_owned(),
                            unit: None,
                            metric_type: None,
                            role: m.role,
                            direction: m.direction.unwrap_or(MetricDirection::Increase),
                            free_text: true,
                            ni_margin: None,
                            capping: None,
                        });
                    }
                }
                (Some(_), Some(_)) => errors.push(field(
                    format!("/metrics/{i}/name"),
                    "Give a catalog key or a free-text name, not both.",
                )),
                (None, None) => errors.push(field(
                    format!("/metrics/{i}/key"),
                    "Give a catalog key or, for manual results, a name.",
                )),
            }
            // Guardrails store their margin: the given one, else the setting as it is now (O3).
            if errors.len() == errors_before
                && let Some(r) = out.get_mut(before)
                && r.role == MetricRole::Guardrail
            {
                r.ni_margin = Some(m.ni_margin.unwrap_or(default_margin));
            }
        }
        Ok(out)
    }

    pub(crate) async fn create_experiment(
        &self,
        cx: &Ctx,
        input: CreateExperiment,
        project: Option<&str>,
    ) -> Result<Experiment, AbError> {
        self.module_access(cx, Action::Write)?;
        let project_id = self.write_project(cx, project).await?;
        self.authorize_in_project(cx, Action::Write, project_id)
            .await?;
        let defaults = self.deps.settings.get(&DEFAULTS);
        let mut errors = Vec::new();
        let surface = input.surface.unwrap_or_else(|| {
            errors.push(field("/surface", "Choose web or product."));
            Surface::Web
        });
        let owner_id = input
            .owner_id
            .map_or_else(|| cx.actor().user_id().as_uuid(), |o| o.as_uuid());
        let f = Fields {
            title: input.title.trim().to_owned(),
            hypothesis: input.hypothesis.clone(),
            owner_id,
            surface,
            unit_type: input.unit_type.unwrap_or_else(|| default_unit(surface)),
            delivery: input.delivery,
            property: None,
            results_mode: input.results_mode.unwrap_or(ResultsMode::Automatic),
            analysis_mode: input.analysis_mode.unwrap_or(AnalysisMode::Fixed),
            audience_id: input.audience_id.map(|a| a.as_uuid()),
            condition: input.condition.clone(),
            coverage: input.coverage.unwrap_or(1.0),
            planned_units_per_arm: input.planned_units_per_arm,
            mde_rel: input.mde_rel,
            alpha: input.alpha.unwrap_or(defaults.alpha),
            power: input.power.unwrap_or(defaults.power),
            max_duration_days: input
                .max_duration_days
                .unwrap_or_else(|| i64::from(defaults.max_duration_days)),
            cuped: input.cuped.unwrap_or(false),
            auto_stop_on_breach: input.auto_stop_on_breach.unwrap_or(false),
            sticky_bucketing: input.sticky_bucketing.unwrap_or(false),
            start_at: None,
            end_at: None,
            overlap_ok: false,
            price_change: false,
        };
        check_fields(&f, &mut errors);
        let variants = sorted(&input.variants.clone().unwrap_or_else(|| {
            vec![
                NewVariant {
                    key: "A".into(),
                    name: "Control".into(),
                    description: String::new(),
                    weight: 0.5,
                },
                NewVariant {
                    key: "B".into(),
                    name: "Variant B".into(),
                    description: String::new(),
                    weight: 0.5,
                },
            ]
        }));
        if input.variants.is_some() {
            check_variants(&input.variants.clone().unwrap_or_default(), &mut errors);
        }
        self.check_owner(owner_id, &mut errors).await?;
        let origin = self
            .check_origin(cx, input.origin_task.as_deref(), &mut errors)
            .await?;
        let mut f = f;
        if let Some(p) = input.property.as_deref() {
            f.property = self.lookup_property(cx, p, project_id, &mut errors).await?;
        }
        let metrics = self
            .resolve_metrics(cx, &input.metrics, f.results_mode, &mut errors)
            .await?;
        check_metrics(&metrics, &f, &mut errors);
        let environment = input
            .environment
            .clone()
            .unwrap_or_else(|| "production".to_owned());
        if self
            .check_environment("/environment", &environment)
            .is_err()
        {
            errors.push(field("/environment", "This environment is not configured."));
        }
        let (Some(origin), true) = (origin, errors.is_empty()) else {
            return Err(AbError::Invalid(errors));
        };
        let ai_drafted = input.ai_drafted || is_agent(cx);

        let mut tx = self.begin_write(cx).await?;
        // Decision 17: the origin task belongs to the experiment's project (the graph entity's
        // project, so no other module's table is read).
        if Self::scoped(cx) {
            let task_project = self
                .deps
                .graph
                .project_of(&mut tx, origin.id.as_uuid())
                .await
                .map_err(unavailable)?;
            if !Self::same_project(cx, task_project, project_id) {
                return Err(AbError::Invalid(vec![FieldError::new(
                    "/origin_task",
                    "ab.task_in_other_project",
                    "The task belongs to another project.",
                )]));
            }
        }
        if let Some(audience) = f.audience_id {
            let found: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM experiments.audience WHERE id = $1")
                    .bind(audience)
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            if found.is_none() {
                return Err(invalid("/audience_id", "The audience does not exist."));
            }
        }
        let mut targeting = Vec::new();
        self.check_targeting(
            &mut tx,
            f.property.as_ref().map(|p| p.0),
            f.condition.as_ref(),
            None,
            false,
            &mut targeting,
        )
        .await?;
        if !targeting.is_empty() {
            return Err(AbError::Invalid(targeting));
        }
        let id = Uuid::now_v7();
        let key = self
            .deps
            .graph
            .register_entity_in_project(
                &mut tx,
                NewEntity {
                    id,
                    prefix: EXPERIMENT,
                    title: f.title.clone(),
                    chip_state: Some(ExperimentStatus::Draft.as_str().to_owned()),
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
            "INSERT INTO experiments.experiment (
                id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via,
                title, status, origin_task_id, origin_task_key, owner_id, ai_drafted, surface,
                property_id, property_slug, unit_type, delivery, hypothesis, audience_id, condition,
                coverage, sticky_bucketing, planned_units_per_arm, mde_rel, alpha, power,
                max_duration_days, analysis_mode, results_mode, cuped, auto_stop_on_breach,
                project_id)
             VALUES ($1, $2, $3, $3, $4, $4, $5, $5, $6, 'draft', $7, $8, $9, $10, $11, $12, $13, $14,
                $15, $16, $17, $18, $19::float8::numeric, $20, $21, $22::float8::numeric,
                $23::float8::numeric, $24::float8::numeric, $25, $26, $27, $28, $29, $30)",
        )
        .bind(id)
        .bind(number)
        .bind(cx.now())
        .bind(user)
        .bind(&actor)
        .bind(&f.title)
        .bind(origin.id.as_uuid())
        .bind(&origin.key)
        .bind(f.owner_id)
        .bind(ai_drafted)
        .bind(f.surface.as_str())
        .bind(f.property.as_ref().map(|p| p.0))
        .bind(f.property.as_ref().map(|p| p.1.as_str()))
        .bind(f.unit_type.as_str())
        .bind(f.delivery.map(Delivery::as_str))
        .bind(&f.hypothesis)
        .bind(f.audience_id)
        .bind(&f.condition)
        .bind(f.coverage)
        .bind(f.sticky_bucketing)
        .bind(f.planned_units_per_arm)
        .bind(f.mde_rel)
        .bind(f.alpha)
        .bind(f.power)
        .bind(f.max_duration_days)
        .bind(f.analysis_mode.as_str())
        .bind(f.results_mode.as_str())
        .bind(f.cuped)
        .bind(f.auto_stop_on_breach)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        if environment != "production" {
            sqlx::query("UPDATE experiments.experiment SET environment = $2 WHERE id = $1")
                .bind(id)
                .bind(&environment)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
        insert_variants(&mut tx, id, &variants).await?;
        insert_metrics(&mut tx, id, &metrics).await?;
        // The experiment owns the link: any number of experiments per task, one origin each.
        self.deps
            .graph
            .set_fk_link(
                &mut tx,
                id,
                Some(origin.id.as_uuid()),
                "proposed_in",
                "fk:origin_task",
            )
            .await
            .map_err(unavailable)?;
        let row = fetch(&mut tx, &super::read::Which::Id(id), false).await?;
        self.emit(
            &mut tx,
            "ab.experiment.created",
            &row,
            row.version,
            &ExperimentCreatedV1 {
                number,
                title: f.title.clone(),
                surface: f.surface,
                unit_type: f.unit_type,
                owner_id: f.owner_id,
                origin_task: Some(origin.key.clone()),
                ai_drafted,
            },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    pub(crate) async fn update_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        patch: UpdateExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        self.module_access(cx, Action::Write)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        // First look, to authorize before other modules are called.
        let mut tx = self.begin(cx).await?;
        let seen = fetch(&mut tx, &which, false).await;
        tx.rollback().await.map_err(unavailable)?;
        let seen = seen?;
        seen.require(cx, Action::Read)?;
        seen.require(cx, Action::Write)?;
        self.authorize_in_project(cx, Action::Write, seen.project_id)
            .await?;
        self.can_edit(cx, &seen)?;
        if is_agent(cx) && expected.is_none() {
            return Err(AbError::PreconditionRequired);
        }

        let mut errors = Vec::new();
        let property = match &patch.property {
            Some(Some(p)) => Some(
                self.lookup_property(cx, p, seen.project_id, &mut errors)
                    .await?,
            ),
            _ => None,
        };
        if let Some(owner) = patch.owner_id {
            self.check_owner(owner.as_uuid(), &mut errors).await?;
        }
        let new_metrics = match &patch.metrics {
            Some(m) => {
                let mode = patch.results_mode.unwrap_or(seen.results_mode);
                Some(self.resolve_metrics(cx, m, mode, &mut errors).await?)
            }
            None => None,
        };

        let mut tx = self.begin_write(cx).await?;
        let row = fetch(&mut tx, &which, true).await?;
        if expected.is_some_and(|e| e != row.version) {
            return Err(AbError::VersionConflict {
                current: row.version,
            });
        }
        self.can_edit(cx, &row)?;
        let editing_structure = matches!(
            row.status,
            ExperimentStatus::Draft | ExperimentStatus::Review
        );
        let structure = [
            ("/surface", patch.surface.is_some()),
            ("/unit_type", patch.unit_type.is_some()),
            ("/delivery", patch.delivery.is_some()),
            ("/property", patch.property.is_some()),
            ("/variants", patch.variants.is_some()),
            ("/metrics", patch.metrics.is_some()),
            ("/audience_id", patch.audience_id.is_some()),
            ("/condition", patch.condition.is_some()),
            ("/coverage", patch.coverage.is_some()),
            ("/results_mode", patch.results_mode.is_some()),
            ("/analysis_mode", patch.analysis_mode.is_some()),
            (
                "/planned_units_per_arm",
                patch.planned_units_per_arm.is_some(),
            ),
            ("/mde_rel", patch.mde_rel.is_some()),
            ("/alpha", patch.alpha.is_some()),
            ("/power", patch.power.is_some()),
            ("/max_duration_days", patch.max_duration_days.is_some()),
            ("/cuped", patch.cuped.is_some()),
            ("/auto_stop_on_breach", patch.auto_stop_on_breach.is_some()),
            ("/sticky_bucketing", patch.sticky_bucketing.is_some()),
            ("/start_at", patch.start_at.is_some()),
            ("/end_at", patch.end_at.is_some()),
            ("/overlap_ok", patch.overlap_ok.is_some()),
            ("/price_change", patch.price_change.is_some()),
            ("/starts_after", patch.starts_after.is_some()),
            (
                "/flag",
                patch.flag.is_some() || patch.new_flag.is_some() || patch.flag_values.is_some(),
            ),
            ("/environment", patch.environment.is_some()),
            ("/layer", patch.layer.is_some()),
        ];
        let structural = structure.iter().any(|(_, present)| *present);
        // A running test changes its weights, targeting, coverage and unit, each in a phase of
        // its own (ABT-FR-03); everything else about its design is fixed from the start.
        let running = row.status == ExperimentStatus::Running;
        const PHASE_FIELDS: [&str; 5] = [
            "/variants",
            "/audience_id",
            "/condition",
            "/coverage",
            "/unit_type",
        ];
        if structural && !editing_structure {
            for (pointer, present) in structure {
                if present && !(running && PHASE_FIELDS.contains(&pointer)) {
                    errors.push(field(
                        pointer,
                        if running {
                            "This is fixed once the experiment has started."
                        } else {
                            "This can be changed only while the experiment is a draft or in review."
                        },
                    ));
                }
            }
            if !errors.is_empty() {
                return Err(AbError::Invalid(errors));
            }
        }
        if structural
            && row.status == ExperimentStatus::Review
            && row.review_state == Some(wrapt_ab_api::ReviewState::Approved)
        {
            return Err(AbError::Invalid(vec![field(
                "/review_state",
                "The design is approved; send the test back to draft before changing it.",
            )]));
        }
        if patch.price_signoff.is_some() && !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }

        let old = Fields::from_row(&row);
        let mut f = old.clone();
        if let Some(v) = &patch.title {
            f.title = v.trim().to_owned();
        }
        if let Some(v) = &patch.hypothesis {
            f.hypothesis.clone_from(v);
        }
        if let Some(v) = patch.owner_id {
            f.owner_id = v.as_uuid();
        }
        if let Some(v) = patch.surface {
            f.surface = v;
        }
        if let Some(v) = patch.unit_type {
            f.unit_type = v;
        } else if patch.surface.is_some() && old.unit_type == default_unit(old.surface) {
            // A default unit follows the surface it was derived from.
            f.unit_type = default_unit(f.surface);
        }
        if let Some(v) = patch.delivery {
            f.delivery = v;
        }
        if let Some(p) = property {
            f.property = p;
        } else if matches!(patch.property, Some(None)) {
            f.property = None;
        }
        if let Some(v) = patch.results_mode {
            f.results_mode = v;
        }
        if let Some(v) = patch.analysis_mode {
            f.analysis_mode = v;
        }
        if let Some(v) = patch.audience_id {
            f.audience_id = v.map(|a| a.as_uuid());
        }
        if let Some(v) = &patch.condition {
            f.condition.clone_from(v);
        }
        if let Some(v) = patch.coverage {
            f.coverage = v;
        }
        if let Some(v) = patch.planned_units_per_arm {
            f.planned_units_per_arm = v;
        }
        if let Some(v) = patch.mde_rel {
            f.mde_rel = v;
        }
        if let Some(v) = patch.alpha {
            f.alpha = v;
        }
        if let Some(v) = patch.power {
            f.power = v;
        }
        if let Some(v) = patch.max_duration_days {
            f.max_duration_days = v;
        }
        if let Some(v) = patch.cuped {
            f.cuped = v;
        }
        if let Some(v) = patch.auto_stop_on_breach {
            f.auto_stop_on_breach = v;
        }
        if let Some(v) = patch.sticky_bucketing {
            f.sticky_bucketing = v;
        }
        if let Some(v) = patch.start_at {
            f.start_at = v;
        }
        if let Some(v) = patch.end_at {
            f.end_at = v;
        }
        if let Some(v) = patch.overlap_ok {
            f.overlap_ok = v;
        }
        if let Some(v) = patch.price_change {
            f.price_change = v;
        }

        let stored_variants = variants_of(&mut tx, row.id).await?;
        let stored_new: Vec<NewVariant> = stored_variants
            .iter()
            .map(|v| NewVariant {
                key: v.key.clone(),
                name: v.name.clone(),
                description: v.description.clone(),
                weight: v.weight,
            })
            .collect();
        let variants = patch
            .variants
            .as_ref()
            .map_or_else(|| stored_new.clone(), |v| sorted(v));
        let stored_metrics: Vec<Resolved> = metrics_of(&mut tx, row.id)
            .await?
            .into_iter()
            .map(|m| Resolved {
                key: m.key,
                version: m.version,
                name: m.name,
                unit: m.unit,
                metric_type: m.metric_type,
                role: m.role,
                direction: m.direction,
                free_text: m.free_text,
                ni_margin: m.ni_margin,
                capping: m.capping,
            })
            .collect();
        let metrics = new_metrics.unwrap_or_else(|| stored_metrics.clone());

        // Rules: the scalar ones always on what the patch touched, the structural ones on the
        // whole state when structure changes.
        if structural {
            check_fields(&f, &mut errors);
            if patch.variants.is_some() {
                check_variants(patch.variants.as_deref().unwrap_or_default(), &mut errors);
            }
            check_metrics(&metrics, &f, &mut errors);
        } else {
            let mut scalar = Vec::new();
            check_fields(&f, &mut scalar);
            errors.extend(scalar.into_iter().filter(|e| {
                (patch.title.is_some() && e.pointer == "/title")
                    || (patch.hypothesis.is_some() && e.pointer == "/hypothesis")
            }));
        }
        if let Some(Some(audience)) = patch.audience_id {
            let found: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM experiments.audience WHERE id = $1")
                    .bind(audience.as_uuid())
                    .fetch_optional(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            if found.is_none() {
                errors.push(field("/audience_id", "The audience does not exist."));
            }
        }
        if running && patch.variants.is_some() {
            let same_arms = variants.len() == stored_new.len()
                && variants.iter().zip(&stored_new).all(|(a, b)| {
                    a.key == b.key && a.name.trim() == b.name && a.description == b.description
                });
            if !same_arms {
                errors.push(field(
                    "/variants",
                    "Only the weights can change while the experiment runs.",
                ));
            }
        }
        // What a running test's change does to its phases (ABT-FR-03, ADR-0071 section 2).
        let weights_changed = running
            && variants.iter().map(|v| v.weight).collect::<Vec<_>>()
                != stored_new.iter().map(|v| v.weight).collect::<Vec<_>>();
        let targeting_changed = running
            && (f.audience_id != old.audience_id
                || f.condition != old.condition
                || f.unit_type != old.unit_type);
        let coverage_lowered = running && f.coverage < old.coverage;
        let coverage_raised = running && f.coverage > old.coverage;
        let new_phase = weights_changed || targeting_changed || coverage_lowered;
        let phase_reason = patch
            .phase_reason
            .as_deref()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .map(str::to_owned);
        if new_phase && phase_reason.is_none() {
            errors.push(field(
                "/phase_reason",
                "Say why the weights, targeting, coverage or unit change; it starts a new phase.",
            ));
        }
        let starts_after = match &patch.starts_after {
            Some(keys) => Some(
                self.resolve_dependencies(&mut tx, row.id, keys, &mut errors)
                    .await?,
            ),
            None => None,
        };
        let environment = patch
            .environment
            .clone()
            .unwrap_or_else(|| row.environment.clone());
        if patch.environment.is_some()
            && self
                .check_environment("/environment", &environment)
                .is_err()
        {
            errors.push(field("/environment", "This environment is not configured."));
        }
        let arm_values: Vec<(String, Option<Value>)> = stored_variants
            .iter()
            .map(|v| (v.key.clone(), v.flag_value.clone()))
            .filter(|(k, _)| variants.iter().any(|n| &n.key == k))
            .collect();
        let binding = self
            .plan_binding(&mut tx, cx, &row, &patch, &arm_values, &mut errors)
            .await?;
        if patch.condition.is_some()
            || patch.audience_id.is_some()
            || binding.flag.is_some()
            || patch.property.is_some()
        {
            self.check_targeting(
                &mut tx,
                f.property.as_ref().map(|p| p.0),
                f.condition.as_ref(),
                f.audience_id,
                binding
                    .resulting
                    .as_ref()
                    .is_some_and(|b| b.browser_visible),
                &mut errors,
            )
            .await?;
        }
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }

        let mut changes: BTreeMap<String, FieldChange> = BTreeMap::new();
        for (name, change) in &binding.changes {
            changes.insert(name.clone(), change.clone());
        }
        track(&mut changes, "environment", &row.environment, &environment)?;
        let layer_change = match &patch.layer {
            Some(slot) => {
                let current: Option<String> = match row.layer_id {
                    Some(id) => {
                        sqlx::query_scalar("SELECT key FROM experiments.layer WHERE id = $1")
                            .bind(id)
                            .fetch_optional(&mut *tx)
                            .await
                            .map_err(unavailable)?
                    }
                    None => None,
                };
                let before = current.zip(row.layer_start.zip(row.layer_end)).map(
                    |(layer, (start, end))| json!({"layer": layer, "start": start, "end": end}),
                );
                let after = slot
                    .as_ref()
                    .map(|s| json!({"layer": s.layer, "start": s.start, "end": s.end}));
                if before != after {
                    changes.insert(
                        "layer".into(),
                        FieldChange {
                            from: json!(before),
                            to: json!(after),
                        },
                    );
                    true
                } else {
                    false
                }
            }
            None => false,
        };
        track(&mut changes, "title", &old.title, &f.title)?;
        track(&mut changes, "hypothesis", &old.hypothesis, &f.hypothesis)?;
        track(&mut changes, "owner_id", &old.owner_id, &f.owner_id)?;
        track(&mut changes, "surface", &old.surface, &f.surface)?;
        track(&mut changes, "unit_type", &old.unit_type, &f.unit_type)?;
        track(&mut changes, "delivery", &old.delivery, &f.delivery)?;
        track(
            &mut changes,
            "property",
            &old.property.as_ref().map(|p| &p.1),
            &f.property.as_ref().map(|p| &p.1),
        )?;
        track(
            &mut changes,
            "results_mode",
            &old.results_mode,
            &f.results_mode,
        )?;
        track(
            &mut changes,
            "analysis_mode",
            &old.analysis_mode,
            &f.analysis_mode,
        )?;
        track(
            &mut changes,
            "audience_id",
            &old.audience_id,
            &f.audience_id,
        )?;
        track(&mut changes, "condition", &old.condition, &f.condition)?;
        track(&mut changes, "coverage", &old.coverage, &f.coverage)?;
        track(
            &mut changes,
            "planned_units_per_arm",
            &old.planned_units_per_arm,
            &f.planned_units_per_arm,
        )?;
        track(&mut changes, "mde_rel", &old.mde_rel, &f.mde_rel)?;
        track(&mut changes, "alpha", &old.alpha, &f.alpha)?;
        track(&mut changes, "power", &old.power, &f.power)?;
        track(
            &mut changes,
            "max_duration_days",
            &old.max_duration_days,
            &f.max_duration_days,
        )?;
        track(&mut changes, "cuped", &old.cuped, &f.cuped)?;
        track(
            &mut changes,
            "auto_stop_on_breach",
            &old.auto_stop_on_breach,
            &f.auto_stop_on_breach,
        )?;
        track(
            &mut changes,
            "sticky_bucketing",
            &old.sticky_bucketing,
            &f.sticky_bucketing,
        )?;
        track(&mut changes, "start_at", &old.start_at, &f.start_at)?;
        track(&mut changes, "end_at", &old.end_at, &f.end_at)?;
        track(&mut changes, "overlap_ok", &old.overlap_ok, &f.overlap_ok)?;
        track(
            &mut changes,
            "price_change",
            &old.price_change,
            &f.price_change,
        )?;
        let old_dependencies = starts_after_of(&mut tx, row.id).await?;
        if let Some(ids) = &starts_after {
            let keys: Vec<String> = ids.iter().map(|(_, key)| key.clone()).collect();
            track(&mut changes, "starts_after", &old_dependencies, &keys)?;
        }
        let signoff = match patch.price_signoff {
            Some(true) if row.price_signoff_at.is_none() => Some(true),
            Some(false) if row.price_signoff_at.is_some() => Some(false),
            _ => None,
        };
        if let Some(on) = signoff {
            changes.insert(
                "price_signoff".into(),
                FieldChange {
                    from: Value::Bool(!on),
                    to: Value::Bool(on),
                },
            );
        }
        let variants_changed = patch.variants.is_some()
            && variants.iter().map(variant_summary).collect::<Vec<_>>()
                != stored_new.iter().map(variant_summary).collect::<Vec<_>>();
        if variants_changed {
            changes.insert(
                "variants".into(),
                FieldChange {
                    from: Value::Array(stored_new.iter().map(variant_summary).collect()),
                    to: Value::Array(variants.iter().map(variant_summary).collect()),
                },
            );
        }
        let metrics_changed = patch.metrics.is_some()
            && metrics.iter().map(Resolved::summary).collect::<Vec<_>>()
                != stored_metrics
                    .iter()
                    .map(Resolved::summary)
                    .collect::<Vec<_>>();
        if metrics_changed {
            changes.insert(
                "metrics".into(),
                FieldChange {
                    from: Value::Array(stored_metrics.iter().map(Resolved::summary).collect()),
                    to: Value::Array(metrics.iter().map(Resolved::summary).collect()),
                },
            );
        }
        if changes.is_empty() {
            tx.rollback().await.map_err(unavailable)?;
            return self.get_experiment(cx, &row.key()).await;
        }
        // A person's edit takes over an agent's draft.
        let ai_drafted = row.ai_drafted && is_agent(cx);
        if row.ai_drafted && !ai_drafted {
            changes.insert(
                "ai_drafted".into(),
                FieldChange {
                    from: Value::Bool(true),
                    to: Value::Bool(false),
                },
            );
        }

        let version = row
            .version
            .next()
            .ok_or_else(|| unavailable("version exhausted"))?;
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.experiment SET
                title = $2, hypothesis = $3, owner_id = $4, surface = $5, unit_type = $6,
                delivery = $7, property_id = $8, property_slug = $9, results_mode = $10,
                analysis_mode = $11, audience_id = $12, condition = $13,
                coverage = $14::float8::numeric, planned_units_per_arm = $15,
                mde_rel = $16::float8::numeric, alpha = $17::float8::numeric,
                power = $18::float8::numeric, max_duration_days = $19, cuped = $20,
                sticky_bucketing = $21, ai_drafted = $22, version = $23, updated_at = $24,
                updated_by = $25, updated_via = $26, auto_stop_on_breach = $27
             WHERE id = $1",
        )
        .bind(row.id)
        .bind(&f.title)
        .bind(&f.hypothesis)
        .bind(f.owner_id)
        .bind(f.surface.as_str())
        .bind(f.unit_type.as_str())
        .bind(f.delivery.map(Delivery::as_str))
        .bind(f.property.as_ref().map(|p| p.0))
        .bind(f.property.as_ref().map(|p| p.1.as_str()))
        .bind(f.results_mode.as_str())
        .bind(f.analysis_mode.as_str())
        .bind(f.audience_id)
        .bind(&f.condition)
        .bind(f.coverage)
        .bind(f.planned_units_per_arm)
        .bind(f.mde_rel)
        .bind(f.alpha)
        .bind(f.power)
        .bind(f.max_duration_days)
        .bind(f.cuped)
        .bind(f.sticky_bucketing)
        .bind(ai_drafted)
        .bind(version)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(&actor)
        .bind(f.auto_stop_on_breach)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.experiment SET start_at = $2, planned_end_at = $3,
                overlap_ok = $4, price_change = $5, environment = $6 WHERE id = $1",
        )
        .bind(row.id)
        .bind(f.start_at)
        .bind(f.end_at)
        .bind(f.overlap_ok)
        .bind(f.price_change)
        .bind(&environment)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        // A price change that is dropped takes its sign-off with it.
        let signoff = if !f.price_change && row.price_signoff_at.is_some() {
            Some(false)
        } else {
            signoff
        };
        match signoff {
            Some(true) => {
                sqlx::query("UPDATE experiments.experiment SET price_signoff_by = $2, price_signoff_at = $3 WHERE id = $1")
                    .bind(row.id)
                    .bind(cx.actor().user_id().as_uuid())
                    .bind(cx.now())
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            }
            Some(false) => {
                sqlx::query("UPDATE experiments.experiment SET price_signoff_by = NULL, price_signoff_at = NULL WHERE id = $1")
                    .bind(row.id)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            }
            None => {}
        }
        if let Some(ids) = &starts_after {
            sqlx::query("DELETE FROM experiments.dependency WHERE experiment_id = $1")
                .bind(row.id)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            for (dep, _) in ids {
                sqlx::query("INSERT INTO experiments.dependency (experiment_id, starts_after_id) VALUES ($1, $2)")
                    .bind(row.id)
                    .bind(dep)
                    .execute(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            }
        }
        if variants_changed {
            write_variants(&mut tx, row.id, &stored_new, &variants).await?;
        }
        if metrics_changed {
            sqlx::query("DELETE FROM experiments.experiment_metric WHERE experiment_id = $1")
                .bind(row.id)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            insert_metrics(&mut tx, row.id, &metrics).await?;
        }
        if binding.touched() {
            self.apply_binding(&mut tx, row.id, &binding).await?;
        }
        if layer_change && let Some(slot) = &patch.layer {
            self.set_experiment_layer(&mut tx, &row, slot.as_ref())
                .await?;
        }
        if changes.contains_key("title") {
            self.deps
                .graph
                .update_entity(
                    &mut tx,
                    row.id,
                    EntityMetaPatch {
                        title: Some(f.title.clone()),
                        chip_state: None,
                        acl: None,
                    },
                )
                .await
                .map_err(unavailable)?;
        }
        let mut written = row.clone();
        written.owner_id = f.owner_id;
        self.emit(
            &mut tx,
            "ab.experiment.updated",
            &written,
            version,
            &ExperimentUpdatedV1 { changes },
        )
        .await?;
        if new_phase {
            let reason = phase_reason.unwrap_or_default();
            let n = self
                .start_next_phase(&mut tx, cx, &row, &variants, &f, &reason)
                .await?;
            self.emit(
                &mut tx,
                "ab.experiment.phase_started",
                &written,
                version,
                &ExperimentPhaseStartedV1 { phase: n, reason },
            )
            .await?;
        } else if coverage_raised {
            sqlx::query("UPDATE experiments.phase SET coverage = $2::float8::numeric WHERE experiment_id = $1 AND ended_at IS NULL")
                .bind(row.id)
                .bind(f.coverage)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
        }
        if running {
            self.payload_changed(&mut tx, row.property_id).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    /// D18: reviewers and admins edit any experiment; the owner (or a person on its ACL) edits
    /// their own while it is a draft or in review. Guests never edit.
    fn can_edit(&self, cx: &Ctx, row: &Row) -> Result<(), AbError> {
        let p = cx.principal();
        if p.role == wrapt_core::principal::Role::Guest {
            return Err(AbError::Forbidden);
        }
        // An agent changes a live experiment only through a proposal a person approves.
        if is_agent(cx)
            && !matches!(
                row.status,
                ExperimentStatus::Draft | ExperimentStatus::Review
            )
        {
            return Err(AbError::Forbidden);
        }
        if self.is_reviewer(p) {
            return Ok(());
        }
        let owner = row.owner_id == p.user_id.as_uuid();
        let mine = owner || row.acl_principals.contains(&p.user_id.as_uuid());
        // The owner also adjusts a running test (weights, targeting, words).
        if (mine
            && matches!(
                row.status,
                ExperimentStatus::Draft | ExperimentStatus::Review
            ))
            || (owner && row.status == ExperimentStatus::Running)
        {
            Ok(())
        } else {
            Err(AbError::Forbidden)
        }
    }
}

async fn insert_variants(
    tx: &mut Tx,
    experiment: Uuid,
    variants: &[NewVariant],
) -> Result<(), AbError> {
    for (idx, v) in variants.iter().enumerate() {
        sqlx::query(
            "INSERT INTO experiments.variant (id, experiment_id, idx, key, name, description, weight, is_control)
             VALUES ($1, $2, $3, $4, $5, $6, $7::float8::numeric, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(experiment)
        .bind(i64::try_from(idx).map_err(unavailable)?)
        .bind(&v.key)
        .bind(v.name.trim())
        .bind(&v.description)
        .bind(v.weight)
        .bind(v.key == "A")
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

async fn insert_metrics(
    tx: &mut Tx,
    experiment: Uuid,
    metrics: &[Resolved],
) -> Result<(), AbError> {
    for (position, m) in metrics.iter().enumerate() {
        sqlx::query(
            "INSERT INTO experiments.experiment_metric (id, experiment_id, metric_key, metric_version,
                metric_name, metric_unit, metric_type, role, direction, free_text, position,
                ni_margin, capping)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12::float8::numeric, $13)",
        )
        .bind(Uuid::now_v7())
        .bind(experiment)
        .bind(&m.key)
        .bind(m.version)
        .bind(&m.name)
        .bind(&m.unit)
        .bind(&m.metric_type)
        .bind(m.role.as_str())
        .bind(m.direction.as_str())
        .bind(m.free_text)
        .bind(i64::try_from(position).map_err(unavailable)?)
        .bind(m.ni_margin.unwrap_or(DEFAULT_NI_MARGIN))
        .bind(
            m.capping
                .map(|c| serde_json::to_value(c).map_err(unavailable))
                .transpose()?,
        )
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

/// Writes the arms of an experiment. When only names, descriptions and weights differ, the rows
/// are updated in place so QA marks and flag values survive.
async fn write_variants(
    tx: &mut Tx,
    experiment: Uuid,
    stored: &[NewVariant],
    variants: &[NewVariant],
) -> Result<(), AbError> {
    let same_keys =
        stored.len() == variants.len() && stored.iter().zip(variants).all(|(a, b)| a.key == b.key);
    if !same_keys {
        sqlx::query("DELETE FROM experiments.variant WHERE experiment_id = $1")
            .bind(experiment)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        return insert_variants(tx, experiment, variants).await;
    }
    for v in variants {
        sqlx::query(
            "UPDATE experiments.variant SET name = $3, description = $4,
                weight = $5::float8::numeric WHERE experiment_id = $1 AND key = $2",
        )
        .bind(experiment)
        .bind(&v.key)
        .bind(v.name.trim())
        .bind(&v.description)
        .bind(v.weight)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    Ok(())
}

impl Service {
    /// The experiments `keys` name, as `(id, key)`; unknown keys, itself and cycles are field
    /// errors.
    async fn resolve_dependencies(
        &self,
        tx: &mut Tx,
        this: Uuid,
        keys: &[String],
        errors: &mut Vec<FieldError>,
    ) -> Result<Vec<(Uuid, String)>, AbError> {
        let mut out: Vec<(Uuid, String)> = Vec::new();
        for (i, key) in keys.iter().enumerate() {
            let pointer = format!("/starts_after/{i}");
            let Some(which) = parse_key(key).filter(|w| matches!(w, super::read::Which::Number(_)))
            else {
                errors.push(field(pointer, "Name an experiment as AB-n."));
                continue;
            };
            let dep = match fetch(tx, &which, false).await {
                Ok(dep) => dep,
                Err(AbError::NotFound) => {
                    errors.push(field(pointer, "The experiment does not exist."));
                    continue;
                }
                Err(e) => return Err(e),
            };
            if dep.id == this {
                errors.push(field(pointer, "A test cannot start after itself."));
                continue;
            }
            // `this` must not be reachable from `dep` through the dependencies already stored.
            let cycle: Option<i32> = sqlx::query_scalar(
                "WITH RECURSIVE r(id) AS (
                    SELECT $1::uuid
                  UNION
                    SELECT d.starts_after_id FROM experiments.dependency d JOIN r ON d.experiment_id = r.id
                 ) SELECT 1 FROM r WHERE id = $2",
            )
            .bind(dep.id)
            .bind(this)
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?;
            if cycle.is_some() {
                errors.push(field(pointer, "The dependencies would form a cycle."));
                continue;
            }
            if !out.iter().any(|(id, _)| *id == dep.id) {
                out.push((dep.id, dep.key()));
            }
        }
        Ok(out)
    }

    /// Ends the current phase and starts the next with a fresh salt; returns its number.
    async fn start_next_phase(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        variants: &[NewVariant],
        f: &Fields,
        reason: &str,
    ) -> Result<i64, AbError> {
        let n = row.phase + 1;
        let salt = new_salt();
        sqlx::query("UPDATE experiments.phase SET ended_at = $2 WHERE experiment_id = $1 AND ended_at IS NULL")
            .bind(row.id)
            .bind(cx.now())
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let weights: Map<String, Value> = variants
            .iter()
            .map(|v| (v.key.clone(), json!(v.weight)))
            .collect();
        let targeting = targeting_of(f.audience_id, &f.condition, f.unit_type);
        insert_phase(
            tx,
            row.id,
            n,
            cx.now(),
            weights,
            f.coverage,
            &targeting,
            &salt,
            Some(reason),
        )
        .await?;
        sqlx::query("UPDATE experiments.experiment SET phase = $2, salt = $3 WHERE id = $1")
            .bind(row.id)
            .bind(n)
            .bind(&salt)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(n)
    }
}

/// A fresh random phase salt: 16 lower-case hex characters from the operating system.
pub(crate) fn new_salt() -> String {
    use rand::RngCore;
    let mut bytes = [0_u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Inserts one phase row; the weights are recorded by variant key and the targeting by a hash
/// of the audience, condition and unit.
#[allow(clippy::too_many_arguments)]
pub(super) async fn insert_phase(
    tx: &mut Tx,
    experiment: Uuid,
    n: i64,
    at: Timestamp,
    weights: Map<String, Value>,
    coverage: f64,
    targeting: &Value,
    salt: &str,
    reason: Option<&str>,
) -> Result<(), AbError> {
    sqlx::query(
        "INSERT INTO experiments.phase (experiment_id, n, started_at, weights, coverage,
            targeting_hash, salt, reason)
         VALUES ($1, $2, $3, $4, $5::float8::numeric, md5($6::text), $7, $8)",
    )
    .bind(experiment)
    .bind(n)
    .bind(at)
    .bind(Value::Object(weights))
    .bind(coverage)
    .bind(targeting.to_string())
    .bind(salt)
    .bind(reason)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// The targeting a phase records.
pub(super) fn targeting_of(
    audience: Option<Uuid>,
    condition: &Option<Value>,
    unit: ExperimentUnit,
) -> Value {
    json!({"audience": audience, "condition": condition, "unit": unit.as_str()})
}
