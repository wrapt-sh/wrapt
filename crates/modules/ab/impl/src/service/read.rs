//! Reading an experiment: the row, its arms and metrics, its links and the names around it.

use serde_json::Value;
use sqlx::{Row as _, postgres::PgRow};
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, AnalysisMode, Delivery, EXPERIMENT, Experiment, ExperimentId, ExperimentLink,
    ExperimentMetric, ExperimentStatus, ExperimentUnit, MODULE, MetricRole, PersonRef, PropertyRef,
    ResultsMode, ReviewState, StopReason, Surface, TaskChip, Variant, VariantId,
};
use wrapt_authz::{Action, Resource, Visibility, require};
use wrapt_core::id::UserId;
use wrapt_core::refs::{HumanKey, Ref};
use wrapt_core::{Ctx, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_graph::{LinkDirection, LinksQuery};

use super::{Service, denied, unavailable};

/// The columns of an experiment row. Numerics are read as floats.
macro_rules! select {
    () => {
        "SELECT id, number, version, created_at, updated_at, archived_at,
    title, hypothesis, status, review_state, stop_reason, surface, unit_type, delivery, owner_id,
    origin_task_key, ai_drafted, phase, visibility, acl_principals, data_class,
    property_id, property_slug, results_mode, analysis_mode, audience_id, condition,
    coverage::float8 AS coverage, planned_units_per_arm, mde_rel::float8 AS mde_rel,
    alpha::float8 AS alpha, power::float8 AS power, max_duration_days, cuped, auto_stop_on_breach, sticky_bucketing,
    start_at, planned_end_at, started_at, stopped_at, stopped_reason_text, rejection_reason,
    approved_by, approved_at, start_blocked_reason, overlap_ok, price_change, price_signoff_at,
    flag_id, layer_id, tombstone_origin_ref, removal_task_key, environment,
    layer_start::float8 AS layer_start, layer_end::float8 AS layer_end, project_id
    FROM experiments.experiment"
    };
}

/// An experiment row as stored.
#[derive(Debug, Clone)]
pub(crate) struct Row {
    pub(crate) id: Uuid,
    pub(crate) number: i64,
    pub(crate) version: Version,
    pub(crate) created_at: Timestamp,
    pub(crate) updated_at: Timestamp,
    pub(crate) archived_at: Option<Timestamp>,
    pub(crate) title: String,
    pub(crate) hypothesis: String,
    pub(crate) status: ExperimentStatus,
    pub(crate) review_state: Option<ReviewState>,
    pub(crate) stop_reason: Option<StopReason>,
    pub(crate) surface: Surface,
    pub(crate) unit_type: ExperimentUnit,
    pub(crate) delivery: Option<Delivery>,
    pub(crate) owner_id: Uuid,
    pub(crate) origin_task_key: String,
    pub(crate) ai_drafted: bool,
    pub(crate) phase: i64,
    pub(crate) visibility: String,
    pub(crate) acl_principals: Vec<Uuid>,
    pub(crate) data_class: Option<String>,
    pub(crate) property_id: Option<i64>,
    pub(crate) property_slug: Option<String>,
    pub(crate) results_mode: ResultsMode,
    pub(crate) analysis_mode: AnalysisMode,
    pub(crate) audience_id: Option<Uuid>,
    pub(crate) condition: Option<Value>,
    pub(crate) coverage: f64,
    pub(crate) planned_units_per_arm: Option<i64>,
    pub(crate) mde_rel: Option<f64>,
    pub(crate) alpha: f64,
    pub(crate) power: f64,
    pub(crate) max_duration_days: i64,
    pub(crate) cuped: bool,
    pub(crate) auto_stop_on_breach: bool,
    pub(crate) sticky_bucketing: bool,
    pub(crate) start_at: Option<Timestamp>,
    pub(crate) planned_end_at: Option<Timestamp>,
    pub(crate) started_at: Option<Timestamp>,
    pub(crate) stopped_at: Option<Timestamp>,
    pub(crate) stopped_reason_text: Option<String>,
    pub(crate) rejection_reason: Option<String>,
    pub(crate) approved_by: Option<Uuid>,
    pub(crate) approved_at: Option<Timestamp>,
    pub(crate) start_blocked_reason: Option<String>,
    pub(crate) overlap_ok: bool,
    pub(crate) price_change: bool,
    pub(crate) price_signoff_at: Option<Timestamp>,
    pub(crate) flag_id: Option<Uuid>,
    pub(crate) layer_id: Option<Uuid>,
    pub(crate) tombstone_origin_ref: Option<String>,
    pub(crate) removal_task_key: Option<String>,
    pub(crate) environment: String,
    pub(crate) layer_start: Option<f64>,
    pub(crate) layer_end: Option<f64>,
    pub(crate) project_id: Option<Uuid>,
}

fn parse<T: std::str::FromStr>(column: &str, value: &str) -> Result<T, AbError> {
    value
        .parse()
        .map_err(|_| unavailable(format!("bad {column}")))
}

fn parse_opt<T: std::str::FromStr>(
    column: &str,
    value: Option<String>,
) -> Result<Option<T>, AbError> {
    value.map(|v| parse(column, &v)).transpose()
}

impl Row {
    fn from_pg(r: &PgRow) -> Result<Self, AbError> {
        let e = unavailable;
        Ok(Self {
            id: r.try_get("id").map_err(e)?,
            number: r.try_get("number").map_err(e)?,
            version: r.try_get("version").map_err(e)?,
            created_at: r.try_get("created_at").map_err(e)?,
            updated_at: r.try_get("updated_at").map_err(e)?,
            archived_at: r.try_get("archived_at").map_err(e)?,
            title: r.try_get("title").map_err(e)?,
            hypothesis: r.try_get("hypothesis").map_err(e)?,
            status: parse("status", &r.try_get::<String, _>("status").map_err(e)?)?,
            review_state: parse_opt("review_state", r.try_get("review_state").map_err(e)?)?,
            stop_reason: parse_opt("stop_reason", r.try_get("stop_reason").map_err(e)?)?,
            surface: parse("surface", &r.try_get::<String, _>("surface").map_err(e)?)?,
            unit_type: parse(
                "unit_type",
                &r.try_get::<String, _>("unit_type").map_err(e)?,
            )?,
            delivery: parse_opt("delivery", r.try_get("delivery").map_err(e)?)?,
            owner_id: r.try_get("owner_id").map_err(e)?,
            origin_task_key: r.try_get("origin_task_key").map_err(e)?,
            ai_drafted: r.try_get("ai_drafted").map_err(e)?,
            phase: r.try_get("phase").map_err(e)?,
            visibility: r.try_get("visibility").map_err(e)?,
            acl_principals: r.try_get("acl_principals").map_err(e)?,
            data_class: r.try_get("data_class").map_err(e)?,
            property_id: r.try_get("property_id").map_err(e)?,
            property_slug: r.try_get("property_slug").map_err(e)?,
            results_mode: parse(
                "results_mode",
                &r.try_get::<String, _>("results_mode").map_err(e)?,
            )?,
            analysis_mode: parse(
                "analysis_mode",
                &r.try_get::<String, _>("analysis_mode").map_err(e)?,
            )?,
            audience_id: r.try_get("audience_id").map_err(e)?,
            condition: r.try_get("condition").map_err(e)?,
            coverage: r.try_get("coverage").map_err(e)?,
            planned_units_per_arm: r.try_get("planned_units_per_arm").map_err(e)?,
            mde_rel: r.try_get("mde_rel").map_err(e)?,
            alpha: r.try_get("alpha").map_err(e)?,
            power: r.try_get("power").map_err(e)?,
            max_duration_days: r.try_get("max_duration_days").map_err(e)?,
            cuped: r.try_get("cuped").map_err(e)?,
            auto_stop_on_breach: r.try_get("auto_stop_on_breach").map_err(e)?,
            sticky_bucketing: r.try_get("sticky_bucketing").map_err(e)?,
            start_at: r.try_get("start_at").map_err(e)?,
            planned_end_at: r.try_get("planned_end_at").map_err(e)?,
            started_at: r.try_get("started_at").map_err(e)?,
            stopped_at: r.try_get("stopped_at").map_err(e)?,
            stopped_reason_text: r.try_get("stopped_reason_text").map_err(e)?,
            rejection_reason: r.try_get("rejection_reason").map_err(e)?,
            approved_by: r.try_get("approved_by").map_err(e)?,
            approved_at: r.try_get("approved_at").map_err(e)?,
            start_blocked_reason: r.try_get("start_blocked_reason").map_err(e)?,
            overlap_ok: r.try_get("overlap_ok").map_err(e)?,
            price_change: r.try_get("price_change").map_err(e)?,
            price_signoff_at: r.try_get("price_signoff_at").map_err(e)?,
            flag_id: r.try_get("flag_id").map_err(e)?,
            layer_id: r.try_get("layer_id").map_err(e)?,
            tombstone_origin_ref: r.try_get("tombstone_origin_ref").map_err(e)?,
            removal_task_key: r.try_get("removal_task_key").map_err(e)?,
            environment: r.try_get("environment").map_err(e)?,
            layer_start: r.try_get("layer_start").map_err(e)?,
            layer_end: r.try_get("layer_end").map_err(e)?,
            project_id: r.try_get("project_id").map_err(e)?,
        })
    }

    pub(crate) fn key(&self) -> String {
        format!("{}-{}", EXPERIMENT.as_str(), self.number)
    }

    /// The authorization view of the row.
    pub(crate) fn require(&self, cx: &Ctx, action: Action) -> Result<(), AbError> {
        // A row of a project the caller does not reach (or where the module is off) is not
        // confirmed (ADR-0112); the system principal and isolation off see every row.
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
}

/// How a caller names an experiment.
pub(crate) enum Which {
    Number(i64),
    Id(Uuid),
}

/// Parses `AB-12` or a UUID; any other spelling is not an address.
pub(crate) fn parse_key(key: &str) -> Option<Which> {
    if key.len() == 36 {
        return Uuid::parse_str(key).ok().map(Which::Id);
    }
    let parsed: HumanKey = key.parse().ok()?;
    if parsed.prefix() != EXPERIMENT || parsed.to_string() != key {
        return None;
    }
    i64::try_from(parsed.number()).ok().map(Which::Number)
}

/// Reads one live row, optionally locking it.
pub(crate) async fn fetch(tx: &mut Tx, which: &Which, lock: bool) -> Result<Row, AbError> {
    let query = match (which, lock) {
        (Which::Number(n), false) => sqlx::query(concat!(
            select!(),
            " WHERE number = $1 AND deleted_at IS NULL"
        ))
        .bind(*n),
        (Which::Number(n), true) => sqlx::query(concat!(
            select!(),
            " WHERE number = $1 AND deleted_at IS NULL FOR UPDATE"
        ))
        .bind(*n),
        (Which::Id(id), false) => {
            sqlx::query(concat!(select!(), " WHERE id = $1 AND deleted_at IS NULL")).bind(*id)
        }
        (Which::Id(id), true) => sqlx::query(concat!(
            select!(),
            " WHERE id = $1 AND deleted_at IS NULL FOR UPDATE"
        ))
        .bind(*id),
    };
    let row = query
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(AbError::NotFound)?;
    Row::from_pg(&row)
}

/// Everything of an experiment that one transaction reads; the names that need Identity are
/// added by [`Service::render`] after the transaction ends.
pub(crate) struct Loaded {
    pub(crate) row: Row,
    pub(crate) variants: Vec<Variant>,
    pub(crate) metrics: Vec<ExperimentMetric>,
    pub(crate) origin: TaskChip,
    pub(crate) links: Vec<ExperimentLink>,
    pub(crate) starts_after: Vec<String>,
    pub(crate) flag_key: Option<String>,
    pub(crate) layer_key: Option<String>,
    pub(crate) decision: Option<wrapt_ab_api::Decision>,
}

/// Keys of the experiments `experiment` starts after.
pub(crate) async fn starts_after_of(tx: &mut Tx, experiment: Uuid) -> Result<Vec<String>, AbError> {
    let numbers: Vec<i64> = sqlx::query_scalar(
        "SELECT e.number FROM experiments.dependency d
         JOIN experiments.experiment e ON e.id = d.starts_after_id
         WHERE d.experiment_id = $1 ORDER BY e.number",
    )
    .bind(experiment)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(numbers.into_iter().map(|n| format!("AB-{n}")).collect())
}

pub(crate) async fn variants_of(tx: &mut Tx, experiment: Uuid) -> Result<Vec<Variant>, AbError> {
    let rows = sqlx::query(
        "SELECT v.id, v.key, v.name, v.description, v.weight::float8 AS weight, v.is_control,
                v.qa_checked_at, v.flag_value, 'AB-' || e.number AS experiment_key
         FROM experiments.variant v JOIN experiments.experiment e ON e.id = v.experiment_id
         WHERE v.experiment_id = $1 ORDER BY v.idx",
    )
    .bind(experiment)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            Ok(Variant {
                id: VariantId::from_uuid(r.try_get("id").map_err(unavailable)?),
                key: r.try_get("key").map_err(unavailable)?,
                name: r.try_get("name").map_err(unavailable)?,
                description: r.try_get("description").map_err(unavailable)?,
                weight: r.try_get("weight").map_err(unavailable)?,
                is_control: r.try_get("is_control").map_err(unavailable)?,
                qa_checked_at: r.try_get("qa_checked_at").map_err(unavailable)?,
                flag_value: r.try_get("flag_value").map_err(unavailable)?,
                preview_url: format!(
                    "?hx_force={}:{}",
                    r.try_get::<String, _>("experiment_key")
                        .map_err(unavailable)?,
                    r.try_get::<String, _>("key").map_err(unavailable)?
                ),
            })
        })
        .collect()
}

pub(crate) async fn metrics_of(
    tx: &mut Tx,
    experiment: Uuid,
) -> Result<Vec<ExperimentMetric>, AbError> {
    let rows = sqlx::query(
        "SELECT id, metric_key, metric_version, metric_name, metric_unit, metric_type, role,
                direction, free_text, newer_version, ni_margin::float8 AS ni_margin, capping
         FROM experiments.experiment_metric WHERE experiment_id = $1 ORDER BY position, id",
    )
    .bind(experiment)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.iter()
        .map(|r| {
            let e = unavailable;
            let role = parse::<MetricRole>("role", &r.try_get::<String, _>("role").map_err(e)?)?;
            let capping: Option<serde_json::Value> = r.try_get("capping").map_err(e)?;
            Ok(ExperimentMetric {
                ni_margin: (role == MetricRole::Guardrail)
                    .then(|| r.try_get::<f64, _>("ni_margin").map_err(e))
                    .transpose()?,
                capping: capping.and_then(|c| serde_json::from_value(c).ok()),
                id: r.try_get("id").map_err(e)?,
                key: r.try_get("metric_key").map_err(e)?,
                version: r.try_get("metric_version").map_err(e)?,
                name: r.try_get("metric_name").map_err(e)?,
                unit: r.try_get("metric_unit").map_err(e)?,
                metric_type: r.try_get("metric_type").map_err(e)?,
                role,
                direction: parse(
                    "direction",
                    &r.try_get::<String, _>("direction").map_err(e)?,
                )?,
                free_text: r.try_get("free_text").map_err(e)?,
                newer_version: r.try_get::<Option<i64>, _>("newer_version").map_err(e)?,
            })
        })
        .collect()
}

impl Service {
    /// Loads an experiment the caller may read.
    pub(crate) async fn load(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: &Which,
    ) -> Result<Loaded, AbError> {
        let row = fetch(tx, which, false).await?;
        row.require(cx, Action::Read)?;
        let variants = variants_of(tx, row.id).await?;
        let metrics = metrics_of(tx, row.id).await?;
        let origin = self.origin_chip(tx, cx, &row.origin_task_key).await?;
        let links = self.links_of(tx, cx, row.id).await?;
        let starts_after = starts_after_of(tx, row.id).await?;
        let flag_key = match row.flag_id {
            Some(id) => {
                sqlx::query_scalar("SELECT 'FF-' || number FROM experiments.flag WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(unavailable)?
            }
            None => None,
        };
        let layer_key = match row.layer_id {
            Some(id) => sqlx::query_scalar("SELECT key FROM experiments.layer WHERE id = $1")
                .bind(id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?,
            None => None,
        };
        let decision = self.decision_of(tx, row.id).await?;
        Ok(Loaded {
            row,
            variants,
            metrics,
            origin,
            links,
            starts_after,
            flag_key,
            layer_key,
            decision,
        })
    }

    /// The task chip as the viewer may read it; the bare key when the task is not readable.
    pub(crate) async fn origin_chip(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<TaskChip, AbError> {
        let r: Ref = key.parse().map_err(unavailable)?;
        let found = self
            .deps
            .graph
            .resolve_one(tx, cx.principal(), &r)
            .await
            .map_err(unavailable)?;
        Ok(TaskChip {
            key: key.to_owned(),
            title: found.title.unwrap_or_else(|| key.to_owned()),
            status: found.chip_state,
        })
    }

    async fn links_of(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Vec<ExperimentLink>, AbError> {
        let page = self
            .deps
            .graph
            .links(
                tx,
                cx.principal(),
                id,
                &LinksQuery {
                    direction: LinkDirection::Both,
                    ..Default::default()
                },
            )
            .await;
        let page = match page {
            Ok(page) => page,
            // A row without a graph entity (fixtures, a repair pending) has no links.
            Err(wrapt_graph::GraphError::NotFound) => return Ok(Vec::new()),
            Err(e) => return Err(unavailable(e)),
        };
        Ok(page
            .items
            .into_iter()
            .map(|l| ExperimentLink {
                direction: match l.direction {
                    LinkDirection::In => "in",
                    LinkDirection::Out => "out",
                    LinkDirection::Both => "both",
                }
                .to_owned(),
                kind: l.kind,
                key: l.other.canonical_ref.to_string(),
                title: l.other.title,
            })
            .collect())
    }

    /// People by id with one directory lookup; a removed or invisible user keeps the id and
    /// shows `Unknown user`.
    pub(crate) async fn people(&self, ids: &[Uuid]) -> Result<BTreeMap<Uuid, PersonRef>, AbError> {
        // As the single lookup, any person is named whoever asks.
        let cx = &Ctx::system("ab.people", self.deps.clock.clone());
        let users: Vec<UserId> = ids.iter().copied().map(UserId::from_uuid).collect();
        let found = self
            .deps
            .identity
            .display_names(cx, &users)
            .await
            .map_err(unavailable)?;
        Ok(ids
            .iter()
            .map(|id| {
                let name = found
                    .get(&UserId::from_uuid(*id))
                    .map_or_else(|| "Unknown user".to_owned(), |p| p.display_name.clone());
                (
                    *id,
                    PersonRef {
                        id: UserId::from_uuid(*id),
                        name,
                    },
                )
            })
            .collect())
    }

    /// The owner as a person; a removed user keeps the id and shows `Unknown user`.
    pub(crate) async fn person(&self, id: Uuid) -> Result<PersonRef, AbError> {
        let user = self
            .deps
            .identity
            .user(UserId::from_uuid(id))
            .await
            .map_err(unavailable)?;
        Ok(PersonRef {
            id: UserId::from_uuid(id),
            name: user.map_or_else(|| "Unknown user".to_owned(), |u| u.display_name),
        })
    }

    pub(crate) async fn render(&self, l: Loaded) -> Result<Experiment, AbError> {
        let owner = self.person(l.row.owner_id).await?;
        let r = l.row;
        let key = r.key();
        Ok(Experiment {
            id: ExperimentId::from_uuid(r.id),
            url: format!("/ab/{key}"),
            key,
            number: r.number,
            version: r.version,
            created_at: r.created_at,
            updated_at: r.updated_at,
            archived_at: r.archived_at,
            title: r.title,
            hypothesis: r.hypothesis,
            status: r.status,
            surface: r.surface,
            unit_type: r.unit_type,
            delivery: r.delivery,
            owner,
            review_state: r.review_state,
            stop_reason: r.stop_reason,
            origin_task: l.origin,
            ai_drafted: r.ai_drafted,
            phase: r.phase,
            property: r
                .property_id
                .zip(r.property_slug)
                .map(|(id, slug)| PropertyRef {
                    id,
                    slug,
                    name: None,
                }),
            results_mode: r.results_mode,
            analysis_mode: r.analysis_mode,
            variants: l.variants,
            metric_version_changed: l.metrics.iter().any(|m| {
                m.newer_version
                    .zip(m.version)
                    .is_some_and(|(newer, pinned)| newer > pinned)
            }),
            metrics: l.metrics,
            audience_id: r.audience_id.map(wrapt_ab_api::AudienceId::from_uuid),
            condition: r.condition,
            coverage: r.coverage,
            planned_units_per_arm: r.planned_units_per_arm,
            mde_rel: r.mde_rel,
            alpha: r.alpha,
            power: r.power,
            max_duration_days: r.max_duration_days,
            cuped: r.cuped,
            auto_stop_on_breach: r.auto_stop_on_breach,
            sticky_bucketing: r.sticky_bucketing,
            links: l.links,
            start_at: r.start_at,
            end_at: r.planned_end_at,
            started_at: r.started_at,
            stopped_at: r.stopped_at,
            stopped_reason_text: r.stopped_reason_text,
            rejection_reason: r.rejection_reason,
            approved_by: r.approved_by.map(UserId::from_uuid),
            approved_at: r.approved_at,
            start_blocked_reason: r.start_blocked_reason,
            overlap_ok: r.overlap_ok,
            price_change: r.price_change,
            price_signoff_at: r.price_signoff_at,
            flag_id: r.flag_id.map(wrapt_ab_api::FlagId::from_uuid),
            flag: l.flag_key,
            environment: r.environment,
            layer: l
                .layer_key
                .zip(r.layer_start.zip(r.layer_end))
                .map(|(layer, (start, end))| wrapt_ab_api::LayerSlot { layer, start, end }),
            starts_after: l.starts_after,
            tombstone_origin_ref: r.tombstone_origin_ref,
            decision: l.decision,
            removal_task: r.removal_task_key,
            project: None,
            project_id: r.project_id,
        })
    }

    pub(crate) async fn get_experiment(&self, cx: &Ctx, key: &str) -> Result<Experiment, AbError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let loaded = self.load(&mut tx, cx, &which).await;
        tx.rollback().await.map_err(unavailable)?;
        let mut experiment = self.render(loaded?).await?;
        self.attach(
            cx,
            std::slice::from_mut(&mut experiment),
            |e| e.project_id,
            |e, p| e.project = p,
        )
        .await?;
        Ok(experiment)
    }
}
