//! Rules of a flag in one environment: hand-written `force` and `rollout` rules (validated and
//! stored in order) and the `experiment` rule the registry keeps for a running experiment.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ab_api::{AbError, FlagRuleKind, FlagState, NewFlagRule, StopReason};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;

use super::condition::{self, Catalogue, Policy};
use super::{FlagRow, MAX_RULES, field, kill_states, value_matches};
use crate::service::read::Row;
use crate::service::{Service, unavailable};

/// Field errors of a hand-written rule list, with pointers under `/rules`.
pub(crate) fn check_rules(
    flag: &FlagRow,
    rules: &[NewFlagRule],
    catalogue: &Catalogue,
) -> Vec<FieldError> {
    let mut errors = Vec::new();
    if rules.len() > MAX_RULES {
        errors.push(field(
            "/rules",
            "too_many",
            "A flag has at most 50 rules per environment.",
        ));
        return errors;
    }
    for (i, rule) in rules.iter().enumerate() {
        let at = |name: &str| format!("/rules/{i}{name}");
        if rule.kind == FlagRuleKind::Experiment {
            errors.push(field(
                at("/kind"),
                "invalid_value",
                "Experiment rules are created by the registry; write force or rollout rules.",
            ));
            continue;
        }
        if !value_matches(flag.ty, &rule.value) {
            errors.push(field(
                at("/value"),
                "type_mismatch",
                "The value must be of the flag's type.",
            ));
        }
        match (rule.kind, rule.coverage) {
            (FlagRuleKind::Rollout, Some(c)) if c.is_finite() && (0.0..=1.0).contains(&c) => {}
            (FlagRuleKind::Rollout, _) => errors.push(field(
                at("/coverage"),
                "invalid_value",
                "A rollout needs a coverage between 0 and 1.",
            )),
            (_, Some(_)) => errors.push(field(
                at("/coverage"),
                "invalid_value",
                "A force rule has no coverage.",
            )),
            _ => {}
        }
        if let Some(c) = &rule.condition {
            condition::validate(
                c,
                &at("/condition"),
                catalogue,
                Policy {
                    browser_visible: flag.browser_visible,
                },
                &mut errors,
            );
        }
    }
    errors
}

/// Replaces the force and rollout rules of one environment, keeping the experiment rules after
/// them in their order.
pub(crate) async fn replace_hand_rules(
    tx: &mut Tx,
    flag: Uuid,
    environment: &str,
    rules: &[NewFlagRule],
) -> Result<(), wrapt_ab_api::AbError> {
    sqlx::query(
        "DELETE FROM experiments.flag_rule
         WHERE flag_id = $1 AND environment = $2 AND experiment_id IS NULL",
    )
    .bind(flag)
    .bind(environment)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    sqlx::query(
        "UPDATE experiments.flag_rule SET position = position + 1000000
         WHERE flag_id = $1 AND environment = $2",
    )
    .bind(flag)
    .bind(environment)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (i, rule) in rules.iter().enumerate() {
        sqlx::query(
            "INSERT INTO experiments.flag_rule
                (id, flag_id, environment, position, kind, condition, value, coverage)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8::float8::numeric)",
        )
        .bind(Uuid::now_v7())
        .bind(flag)
        .bind(environment)
        .bind(i64::try_from(i).map_err(unavailable)?)
        .bind(rule.kind.as_str())
        .bind(rule.condition.as_ref().filter(|c| !is_everyone(c)))
        .bind(&rule.value)
        .bind(rule.coverage)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
    }
    // Everything left over sits at 1_000_000 or above: the rules of experiments (running ones,
    // and the force rules stopped and shipped ones left).
    let leftover: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM experiments.flag_rule
         WHERE flag_id = $1 AND environment = $2 AND position >= 1000000 ORDER BY position",
    )
    .bind(flag)
    .bind(environment)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    for (i, id) in leftover.into_iter().enumerate() {
        sqlx::query("UPDATE experiments.flag_rule SET position = $2 WHERE id = $1")
            .bind(id)
            .bind(i64::try_from(rules.len() + i).map_err(unavailable)?)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
    }
    Ok(())
}

/// An empty condition means everyone.
fn is_everyone(c: &Value) -> bool {
    c.as_object().is_some_and(serde_json::Map::is_empty)
}

impl Service {
    /// Creates the experiment's single flag rule in its environment, after the hand-written
    /// rules. Called when it starts.
    pub(crate) async fn add_experiment_rule(
        &self,
        tx: &mut Tx,
        row: &Row,
    ) -> Result<(), wrapt_ab_api::AbError> {
        let Some(flag) = row.flag_id else {
            return Ok(());
        };
        self.drop_experiment_rule(tx, row.id).await?;
        // A new experiment supersedes the control or shipped value an earlier one left in this
        // environment: that force rule would otherwise catch everyone before the new rule.
        sqlx::query(
            "DELETE FROM experiments.flag_rule
             WHERE flag_id = $1 AND environment = $2 AND kind = 'force' AND experiment_id IS NOT NULL",
        )
        .bind(flag)
        .bind(&row.environment)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO experiments.flag_rule (id, flag_id, environment, position, kind, experiment_id)
             VALUES ($1, $2, $3,
                COALESCE((SELECT max(position) + 1 FROM experiments.flag_rule
                          WHERE flag_id = $2 AND environment = $3), 0),
                'experiment', $4)",
        )
        .bind(Uuid::now_v7())
        .bind(flag)
        .bind(&row.environment)
        .bind(row.id)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// Removes the experiment's flag rule (stop, kill, archive).
    pub(crate) async fn drop_experiment_rule(
        &self,
        tx: &mut Tx,
        experiment: Uuid,
    ) -> Result<(), wrapt_ab_api::AbError> {
        sqlx::query("DELETE FROM experiments.flag_rule WHERE experiment_id = $1")
            .bind(experiment)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        Ok(())
    }

    /// Stopping an experiment turns its rule, in place, into a `force` rule with the control's
    /// value, so everyone gets the control until the flag is changed (`:decide` with `ship`
    /// switches it with [`force_experiment_value`](Self::force_experiment_value)). The rule
    /// keeps its position and its `experiment_id`; the change is audited as the system, with
    /// the stop reason.
    pub(crate) async fn stop_experiment_rule(
        &self,
        tx: &mut Tx,
        row: &Row,
        reason: StopReason,
        text: Option<&str>,
    ) -> Result<(), AbError> {
        let converted = sqlx::query(
            "UPDATE experiments.flag_rule r SET kind = 'force', condition = NULL, coverage = NULL,
                value = COALESCE(
                    (SELECT v.flag_value FROM experiments.variant v
                      WHERE v.experiment_id = r.experiment_id AND v.is_control),
                    (SELECT f.default_value FROM experiments.flag f WHERE f.id = r.flag_id))
             WHERE r.experiment_id = $1 AND r.kind = 'experiment'
             RETURNING r.flag_id, r.environment, r.value",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let sys = Ctx::system("ab.experiment_stopped", self.deps.clock.clone());
        for r in &converted {
            let flag: Uuid = sqlx::Row::try_get(r, "flag_id").map_err(unavailable)?;
            let environment: String = sqlx::Row::try_get(r, "environment").map_err(unavailable)?;
            let value: Value = sqlx::Row::try_get(r, "value").map_err(unavailable)?;
            let why = text.map_or_else(
                || format!("{} stopped ({})", row.key(), reason.as_str()),
                |t| format!("{} stopped ({}): {t}", row.key(), reason.as_str()),
            );
            self.audit(
                tx,
                &sys,
                flag,
                Some(&environment),
                &json!({"rules": [{"kind": "experiment", "experiment": row.key()}]}),
                &json!({"rules": [{"kind": "force", "value": value, "experiment": row.key()}]}),
                Some(&why),
            )
            .await?;
        }
        Ok(())
    }

    /// Switches the force rule a stopped experiment left on its flag to the value of arm
    /// `variant_key` (a shipped decision), audited as the system.
    ///
    /// Group 5's `:decide` with outcome `ship` calls this in its own transaction, then the
    /// payloads are recompiled by the `payload_changed` call made here.
    ///
    /// # Errors
    /// `NotFound` when the experiment has no such arm or no rule left on a flag.
    pub(crate) async fn force_experiment_value(
        &self,
        tx: &mut Tx,
        experiment_id: Uuid,
        variant_key: &str,
    ) -> Result<(), AbError> {
        let found = sqlx::query(
            "SELECT x.number, x.property_id, v.flag_value FROM experiments.experiment x
             JOIN experiments.variant v ON v.experiment_id = x.id AND v.key = $2
             WHERE x.id = $1",
        )
        .bind(experiment_id)
        .bind(variant_key)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let Some(found) = found else {
            return Err(AbError::NotFound);
        };
        let number: i64 = sqlx::Row::try_get(&found, "number").map_err(unavailable)?;
        let property_id: Option<i64> =
            sqlx::Row::try_get(&found, "property_id").map_err(unavailable)?;
        let value: Option<Value> = sqlx::Row::try_get(&found, "flag_value").map_err(unavailable)?;
        let Some(value) = value else {
            return Err(AbError::NotFound);
        };
        let switched = sqlx::query(
            "UPDATE experiments.flag_rule SET value = $2
             WHERE experiment_id = $1 AND kind = 'force'
             RETURNING flag_id, environment",
        )
        .bind(experiment_id)
        .bind(&value)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        if switched.is_empty() {
            return Err(AbError::NotFound);
        }
        let sys = Ctx::system("ab.experiment_shipped", self.deps.clock.clone());
        for r in &switched {
            let flag: Uuid = sqlx::Row::try_get(r, "flag_id").map_err(unavailable)?;
            let environment: String = sqlx::Row::try_get(r, "environment").map_err(unavailable)?;
            self.audit(
                tx,
                &sys,
                flag,
                Some(&environment),
                &json!({"rules": [{"kind": "force", "experiment": format!("AB-{number}")}]}),
                &json!({"rules": [{"kind": "force", "value": value, "experiment": format!("AB-{number}")}]}),
                Some(&format!("AB-{number} shipped arm {variant_key}")),
            )
            .await?;
        }
        self.payload_changed(tx, property_id).await
    }

    /// What the flag blocks at start: archived, killed in this environment, or another running
    /// experiment already uses it here.
    pub(crate) async fn flag_start_blockers(
        &self,
        tx: &mut Tx,
        row: &Row,
    ) -> Result<Vec<FieldError>, wrapt_ab_api::AbError> {
        let Some(flag_id) = row.flag_id else {
            return Ok(Vec::new());
        };
        let mut errors = Vec::new();
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM experiments.flag WHERE id = $1")
                .bind(flag_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
        if state.as_deref() == Some(FlagState::Archived.as_str()) {
            errors.push(FieldError::new(
                "/flag",
                "flag_archived",
                "The flag is archived.",
            ));
        }
        if kill_states(tx, flag_id)
            .await?
            .contains_key(&row.environment)
        {
            errors.push(FieldError::new(
                "/flag",
                "flag_killed",
                format!(
                    "The flag is killed in {}; restore it before starting.",
                    row.environment
                ),
            ));
        }
        let other: Option<i64> = sqlx::query_scalar(
            "SELECT number FROM experiments.experiment
             WHERE flag_id = $1 AND environment = $2 AND status = 'running' AND id <> $3
               AND deleted_at IS NULL ORDER BY number LIMIT 1",
        )
        .bind(flag_id)
        .bind(&row.environment)
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if let Some(n) = other {
            errors.push(FieldError::new(
                "/flag",
                "flag_in_use",
                format!("AB-{n} already runs on this flag in {}.", row.environment),
            ));
        }
        Ok(errors)
    }

    /// The checklist's `flag` fact: a live flag is bound and every arm has a value of its type.
    pub(crate) async fn flag_bound_fact(
        &self,
        tx: &mut Tx,
        row: &Row,
    ) -> Result<bool, wrapt_ab_api::AbError> {
        let Some(flag_id) = row.flag_id else {
            return Ok(false);
        };
        let flag: Option<(String, String)> =
            sqlx::query_as("SELECT type, state FROM experiments.flag WHERE id = $1")
                .bind(flag_id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
        let Some((ty, state)) = flag else {
            return Ok(false);
        };
        let Ok(ty) = ty.parse::<wrapt_ab_api::FlagType>() else {
            return Ok(false);
        };
        if state != FlagState::Active.as_str() {
            return Ok(false);
        }
        let values: Vec<Option<Value>> = sqlx::query_scalar(
            "SELECT flag_value FROM experiments.variant WHERE experiment_id = $1",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(!values.is_empty()
            && values
                .iter()
                .all(|v| v.as_ref().is_some_and(|v| value_matches(ty, v))))
    }
}
