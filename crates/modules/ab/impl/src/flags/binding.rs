//! Binding a flag to an experiment (draft or review): which flag, and the value each arm
//! serves. Pure planning against the stored state, then one write in the caller's transaction.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ab_api::{AbError, FieldChange, FlagState, FlagType, UpdateExperiment};
use wrapt_authz::Action;
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;

use super::{FlagRow, FlagWhich, fetch_flag, field, parse_flag, value_matches};
use crate::service::read::Row;
use crate::service::{Service, unavailable};

/// The flag an experiment is bound to.
#[derive(Debug, Clone)]
pub(crate) struct BoundFlag {
    pub(crate) id: Uuid,
    pub(crate) key: String,
    pub(crate) ty: FlagType,
    pub(crate) browser_visible: bool,
}

impl From<&FlagRow> for BoundFlag {
    fn from(f: &FlagRow) -> Self {
        Self {
            id: f.id,
            key: f.key(),
            ty: f.ty,
            browser_visible: f.browser_visible,
        }
    }
}

/// What a patch does to the binding.
#[derive(Debug, Default)]
pub(crate) struct Binding {
    /// `Some(None)` unbinds, `Some(Some(_))` binds another flag; `None` leaves it.
    pub(crate) flag: Option<Option<BoundFlag>>,
    /// The arms' values to write, by variant key.
    pub(crate) values: BTreeMap<String, Value>,
    /// Clear every arm's value first (the flag changed).
    pub(crate) clear: bool,
    /// The flag the experiment has after the patch.
    pub(crate) resulting: Option<BoundFlag>,
    /// Changed fields for the `ab.experiment.updated` event.
    pub(crate) changes: Vec<(String, FieldChange)>,
}

impl Binding {
    /// Whether the patch touches the binding at all.
    pub(crate) fn touched(&self) -> bool {
        self.flag.is_some() || !self.values.is_empty() || self.clear
    }
}

impl Service {
    async fn bound_flag(&self, tx: &mut Tx, id: Uuid) -> Result<Option<BoundFlag>, AbError> {
        match fetch_flag(tx, &FlagWhich::Id(id), false).await {
            Ok(f) => Ok(Some(BoundFlag::from(&f))),
            Err(AbError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Plans the binding changes of `patch` for `row`, whose arms are `variants` (key, stored
    /// value). Field errors go to `errors`.
    pub(crate) async fn plan_binding(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &Row,
        patch: &UpdateExperiment,
        variants: &[(String, Option<Value>)],
        errors: &mut Vec<FieldError>,
    ) -> Result<Binding, AbError> {
        let current = match row.flag_id {
            Some(id) => self.bound_flag(tx, id).await?,
            None => None,
        };
        let mut plan = Binding {
            resulting: current.clone(),
            ..Binding::default()
        };
        if patch.flag.is_some() && patch.new_flag.is_some() {
            errors.push(field(
                "/new_flag",
                "invalid_value",
                "Bind an existing flag or create one, not both.",
            ));
            return Ok(plan);
        }
        let target: Option<Option<BoundFlag>> = match (&patch.flag, &patch.new_flag) {
            (Some(Some(reference)), _) => {
                match self.resolve_flag(tx, cx, reference, row.project_id).await? {
                    Ok(f) => Some(Some(f)),
                    Err(e) => {
                        errors.push(e);
                        return Ok(plan);
                    }
                }
            }
            (Some(None), _) => Some(None),
            (None, Some(new)) => {
                // Field errors of the new flag carry their own pointers under /new_flag.
                let created = self
                    .create_flag_in(tx, cx, new, "/new_flag", row.project_id)
                    .await?;
                Some(Some(BoundFlag::from(&created)))
            }
            (None, None) => None,
        };
        if let Some(target) = target {
            let changed = target.as_ref().map(|f| f.id) != current.as_ref().map(|f| f.id);
            if changed {
                plan.clear = true;
                plan.changes.push((
                    "flag".to_owned(),
                    FieldChange {
                        from: json!(current.as_ref().map(|f| f.key.clone())),
                        to: json!(target.as_ref().map(|f| f.key.clone())),
                    },
                ));
                plan.flag = Some(target.clone());
                plan.resulting = target;
            }
        }
        if let Some(values) = &patch.flag_values {
            match &plan.resulting {
                None => errors.push(field(
                    "/flag_values",
                    "flag_required",
                    "Bind a flag before giving the arms' values.",
                )),
                Some(flag) => {
                    for (key, value) in values {
                        let at = format!("/flag_values/{key}");
                        if !variants.iter().any(|(k, _)| k == key) {
                            errors.push(field(at, "unknown_variant", "There is no such arm."));
                        } else if !value_matches(flag.ty, value) {
                            errors.push(field(
                                at,
                                "type_mismatch",
                                "The value must be of the flag's type.",
                            ));
                        } else {
                            plan.values.insert(key.clone(), value.clone());
                        }
                    }
                }
            }
        }
        if !plan.values.is_empty() || plan.clear {
            let stored: BTreeMap<&str, &Option<Value>> =
                variants.iter().map(|(k, v)| (k.as_str(), v)).collect();
            let mut after: BTreeMap<String, Value> = BTreeMap::new();
            for (key, old) in &stored {
                let value = plan
                    .values
                    .get(*key)
                    .cloned()
                    .or_else(|| if plan.clear { None } else { (*old).clone() });
                if let Some(v) = value {
                    after.insert((*key).to_owned(), v);
                }
            }
            let before: BTreeMap<String, Value> = variants
                .iter()
                .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
                .collect();
            if before != after {
                plan.changes.push((
                    "flag_values".to_owned(),
                    FieldChange {
                        from: json!(before),
                        to: json!(after),
                    },
                ));
            }
        }
        Ok(plan)
    }

    /// A flag named by `FF-n`, slug or id that an experiment may be bound to.
    async fn resolve_flag(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        reference: &str,
        project: Option<Uuid>,
    ) -> Result<Result<BoundFlag, FieldError>, AbError> {
        let missing = || field("/flag", "invalid_value", "The flag does not exist.");
        let Some(which) = parse_flag(reference) else {
            return Ok(Err(missing()));
        };
        let flag = match fetch_flag(tx, &which, false).await {
            Ok(f) => f,
            Err(AbError::NotFound) => return Ok(Err(missing())),
            Err(e) => return Err(e),
        };
        if flag.require(cx, Action::Read).is_err() {
            return Ok(Err(missing()));
        }
        if !Self::same_project(cx, flag.project_id, project) {
            return Ok(Err(field(
                "/flag",
                "ab.flag_in_other_project",
                "The flag belongs to another project.",
            )));
        }
        if flag.state == FlagState::Archived {
            return Ok(Err(field(
                "/flag",
                "flag_archived",
                "The flag is archived.",
            )));
        }
        Ok(Ok(BoundFlag::from(&flag)))
    }

    /// Writes the planned binding.
    pub(crate) async fn apply_binding(
        &self,
        tx: &mut Tx,
        experiment: Uuid,
        plan: &Binding,
    ) -> Result<(), AbError> {
        if let Some(flag) = &plan.flag {
            sqlx::query("UPDATE experiments.experiment SET flag_id = $2 WHERE id = $1")
                .bind(experiment)
                .bind(flag.as_ref().map(|f| f.id))
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
        }
        if plan.clear {
            sqlx::query(
                "UPDATE experiments.variant SET flag_value = NULL WHERE experiment_id = $1",
            )
            .bind(experiment)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        for (key, value) in &plan.values {
            sqlx::query(
                "UPDATE experiments.variant SET flag_value = $3 WHERE experiment_id = $1 AND key = $2",
            )
            .bind(experiment)
            .bind(key)
            .bind(value)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        }
        Ok(())
    }

    /// Validates an experiment's targeting (inline condition and audience) against the
    /// property's catalogue. `browser_visible` is whether the bound flag reaches browsers.
    pub(crate) async fn check_targeting(
        &self,
        tx: &mut Tx,
        property_id: Option<i64>,
        condition: Option<&Value>,
        audience: Option<Uuid>,
        browser_visible: bool,
        errors: &mut Vec<FieldError>,
    ) -> Result<(), AbError> {
        let properties: Vec<i64> = property_id.into_iter().collect();
        let catalogue = self.catalogue(tx, &properties).await?;
        if let Some(c) = condition
            && c.is_object()
        {
            super::condition::validate(
                c,
                "/condition",
                &catalogue,
                super::condition::Policy { browser_visible },
                errors,
            );
        }
        if let (Some(id), true) = (audience, browser_visible) {
            let saved: Option<Value> =
                sqlx::query_scalar("SELECT condition FROM experiments.audience WHERE id = $1")
                    .bind(id)
                    .fetch_optional(&mut **tx)
                    .await
                    .map_err(unavailable)?;
            if saved.is_some_and(|c| super::condition::uses_pii(&c, &catalogue)) {
                errors.push(field(
                    "/audience_id",
                    "pii_in_browser_payload",
                    "The audience uses a personal-data attribute and the flag reaches browsers.",
                ));
            }
        }
        Ok(())
    }
}
