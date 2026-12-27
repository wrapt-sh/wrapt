//! Layers: mutually exclusive ranges of one property's unit space (ADR-0071 section 4).

use sqlx::Row as _;
use std::collections::BTreeMap;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, CreateLayer, ExperimentStatus, Layer, LayerAllocation, LayerId, LayerSlot,
};
use wrapt_authz::Action;
use wrapt_core::Ctx;
use wrapt_core::page::Page;
use wrapt_db::Tx;

use super::{field, unique_or_unavailable, valid_slug};
use crate::service::new_salt;
use crate::service::read::Row;
use crate::service::{Service, unavailable};

impl Service {
    pub(crate) async fn create_layer_impl(
        &self,
        cx: &Ctx,
        input: CreateLayer,
        project: Option<&str>,
    ) -> Result<Layer, AbError> {
        self.module_access(cx, Action::Write)?;
        let project_id = self.write_project(cx, project).await?;
        self.authorize_in_project(cx, Action::Write, project_id)
            .await?;
        let found = self.property_info(cx, &input.property).await?;
        if !Self::same_project(cx, found.project_id, project_id) {
            return Err(AbError::Invalid(vec![field(
                "/property",
                "ab.property_in_other_project",
                "The property belongs to another project.",
            )]));
        }
        let (property_id, slug) = (found.id, found.slug);
        if !valid_slug(&input.key) {
            return Err(AbError::Invalid(vec![field(
                "/key",
                "invalid_value",
                "Use 2 to 64 lower-case letters, digits and hyphens.",
            )]));
        }
        let id = LayerId::new();
        let created_at = cx.now();
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "INSERT INTO experiments.layer (id, key, salt, property_id, created_at, project_id)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(id.as_uuid())
        .bind(&input.key)
        .bind(new_salt())
        .bind(property_id)
        .bind(created_at)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(|e| unique_or_unavailable(&e))?;
        tx.commit().await.map_err(unavailable)?;
        let mut layer = Layer {
            id,
            key: input.key,
            property: slug,
            allocations: Vec::new(),
            created_at,
            project: None,
            project_id,
        };
        self.attach(
            cx,
            std::slice::from_mut(&mut layer),
            |l| l.project_id,
            |l, p| l.project = p,
        )
        .await?;
        Ok(layer)
    }

    pub(crate) async fn list_layers_impl(
        &self,
        cx: &Ctx,
        property: Option<&str>,
        project: Option<&str>,
    ) -> Result<Page<Layer>, AbError> {
        self.module_access(cx, Action::Read)?;
        let (term, narrow) = self.resolve_read(cx, project).await?;
        let property_id = match property {
            Some(p) => Some(self.property_ref(cx, p).await?.0),
            None => None,
        };
        let mut tx = self.begin(cx).await?;
        let layers = sqlx::query(
            "SELECT id, key, property_id, created_at, project_id FROM experiments.layer
             WHERE ($1::bigint IS NULL OR property_id = $1) ORDER BY key LIMIT 500",
        )
        .bind(property_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        let allocations = sqlx::query(
            "SELECT a.layer_id, 'AB-' || e.number AS experiment,
                    a.range_start::float8 AS range_start, a.range_end::float8 AS range_end
             FROM experiments.layer_allocation a JOIN experiments.experiment e ON e.id = a.experiment_id
             WHERE e.deleted_at IS NULL ORDER BY a.range_start",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut by_layer: BTreeMap<Uuid, Vec<LayerAllocation>> = BTreeMap::new();
        for r in &allocations {
            by_layer
                .entry(r.try_get("layer_id").map_err(unavailable)?)
                .or_default()
                .push(LayerAllocation {
                    experiment: r.try_get("experiment").map_err(unavailable)?,
                    start: r.try_get("range_start").map_err(unavailable)?,
                    end: r.try_get("range_end").map_err(unavailable)?,
                });
        }
        let mut slugs: BTreeMap<i64, String> = BTreeMap::new();
        let mut items = Vec::new();
        for r in &layers {
            let layer_project: Uuid = r.try_get("project_id").map_err(unavailable)?;
            if !term.allows(Some(layer_project)) || narrow.is_some_and(|n| layer_project != n) {
                continue;
            }
            let pid: i64 = r.try_get("property_id").map_err(unavailable)?;
            if let std::collections::btree_map::Entry::Vacant(v) = slugs.entry(pid) {
                let slug = self
                    .deps
                    .properties
                    .get(cx, &pid.to_string())
                    .await?
                    .map_or_else(|| pid.to_string(), |p| p.slug);
                v.insert(slug);
            }
            let id: Uuid = r.try_get("id").map_err(unavailable)?;
            items.push(Layer {
                id: LayerId::from_uuid(id),
                key: r.try_get("key").map_err(unavailable)?,
                property: slugs[&pid].clone(),
                allocations: by_layer.remove(&id).unwrap_or_default(),
                created_at: r.try_get("created_at").map_err(unavailable)?,
                project: None,
                project_id: Some(layer_project),
            });
        }
        self.attach(cx, &mut items, |l| l.project_id, |l, p| l.project = p)
            .await?;
        Ok(Page::new(items, None))
    }

    /// Puts an experiment into a layer slot or takes it out; field errors name `/layer`.
    /// Ranges of other live experiments (draft, review, running) in the layer must not overlap
    /// `[start, end)`.
    pub(crate) async fn set_experiment_layer(
        &self,
        tx: &mut Tx,
        row: &Row,
        slot: Option<&LayerSlot>,
    ) -> Result<(), AbError> {
        sqlx::query("DELETE FROM experiments.layer_allocation WHERE experiment_id = $1")
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let Some(slot) = slot else {
            sqlx::query(
                "UPDATE experiments.experiment SET layer_id = NULL, layer_start = NULL, layer_end = NULL
                 WHERE id = $1",
            )
            .bind(row.id)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
            return Ok(());
        };
        // The layer row is locked until commit, so allocations in one layer serialize (ADR-0071).
        // A layer key is unique per project, so the experiment's own project picks the layer
        // (a row with no project is the first project's).
        let own_project = row
            .project_id
            .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
        let found = sqlx::query(
            "SELECT id, property_id, project_id FROM experiments.layer
             WHERE key = $1 AND project_id = $2 FOR UPDATE",
        )
        .bind(&slot.layer)
        .bind(own_project)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let Some(found) = found else {
            let elsewhere: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM experiments.layer WHERE key = $1)",
            )
            .bind(&slot.layer)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)?;
            return Err(AbError::Invalid(vec![if elsewhere {
                field(
                    "/layer/layer",
                    "ab.layer_in_other_project",
                    "The layer belongs to another project.",
                )
            } else {
                field("/layer/layer", "invalid_value", "The layer does not exist.")
            }]));
        };
        let layer: Uuid = found.try_get("id").map_err(unavailable)?;
        let layer_property: i64 = found.try_get("property_id").map_err(unavailable)?;
        if row.property_id.is_some_and(|p| p != layer_property) {
            return Err(AbError::Invalid(vec![field(
                "/layer/layer",
                "invalid_value",
                "The layer belongs to another property.",
            )]));
        }
        if !(slot.start.is_finite()
            && slot.end.is_finite()
            && (0.0..=1.0).contains(&slot.start)
            && (0.0..=1.0).contains(&slot.end))
        {
            return Err(AbError::Invalid(vec![field(
                "/layer/start",
                "out_of_range",
                "Range ends are between 0 and 1.",
            )]));
        }
        if slot.start >= slot.end {
            return Err(AbError::Invalid(vec![field(
                "/layer/end",
                "invalid_value",
                "The range end must be above its start.",
            )]));
        }
        let live = [
            ExperimentStatus::Draft,
            ExperimentStatus::Review,
            ExperimentStatus::Running,
        ]
        .map(ExperimentStatus::as_str);
        let clash: Option<String> = sqlx::query_scalar(
            "SELECT 'AB-' || e.number FROM experiments.layer_allocation a
             JOIN experiments.experiment e ON e.id = a.experiment_id
             WHERE a.layer_id = $1 AND a.experiment_id <> $2 AND e.deleted_at IS NULL
               AND e.status = ANY($3)
               AND a.range_start < $5::float8::numeric AND a.range_end > $4::float8::numeric
             ORDER BY e.number LIMIT 1",
        )
        .bind(layer)
        .bind(row.id)
        .bind(&live[..])
        .bind(slot.start)
        .bind(slot.end)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if let Some(other) = clash {
            return Err(AbError::Invalid(vec![field(
                "/layer",
                "range_overlap",
                &format!("The range overlaps the one {other} holds in this layer."),
            )]));
        }
        sqlx::query(
            "INSERT INTO experiments.layer_allocation (layer_id, experiment_id, range_start, range_end)
             VALUES ($1, $2, $3::float8::numeric, $4::float8::numeric)",
        )
        .bind(layer)
        .bind(row.id)
        .bind(slot.start)
        .bind(slot.end)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.experiment SET layer_id = $2, layer_start = $3::float8::numeric,
                layer_end = $4::float8::numeric WHERE id = $1",
        )
        .bind(row.id)
        .bind(layer)
        .bind(slot.start)
        .bind(slot.end)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }
}
