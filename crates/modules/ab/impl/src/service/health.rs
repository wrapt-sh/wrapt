//! Health and alerts of running experiments (plan D15) and the results read (D21): the refresh
//! job and `:refresh` run [`Service::run_health`], the page reads what it stored.

use sqlx::Row as _;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, Alert, AlertId, AlertKind, AlertOpenedV1, AlertResolvedV1, ExperimentHealth,
    ExperimentResults, ExperimentStatus, ResultSnapshot, ResultStats, SnapshotId, SnapshotKind,
};
use wrapt_authz::Action;
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;

use super::read::{Row, Which, fetch, parse_key, variants_of};
use super::{Service, is_agent, unavailable};
use crate::health::{Conditions, Stored, StoredDay, Subject, compute, series};

/// The least time between two on-demand refreshes of one experiment.
const REFRESH_INTERVAL_MICROS: i64 = 600_000_000;
/// How long a resolved alert stays on the results page.
const RECENT_ALERT_MICROS: i64 = 30 * 86_400_000_000;

/// The results page's first read: which snapshots carry a new metric needs only the metric names
/// from `stats`, so the wide JSON is fetched for the kept snapshots alone.
const SNAPSHOT_HEADS_SQL: &str = "SELECT id, computed_at, \
    jsonb_path_query_array(stats, '$.metrics[*].metric') AS metric_names \
    FROM experiments.result_snapshot WHERE experiment_id = $1 AND phase = $2 \
    ORDER BY computed_at DESC, id DESC";

/// The alert kinds a health run opens and resolves.
const MANAGED: [AlertKind; 5] = [
    AlertKind::Srm,
    AlertKind::Crossover,
    AlertKind::ExposureGap,
    AlertKind::EndDate,
    AlertKind::SampleReached,
];

fn wanted(c: &Conditions, kind: AlertKind) -> bool {
    match kind {
        AlertKind::Srm => c.srm,
        AlertKind::Crossover => c.crossover,
        AlertKind::ExposureGap => c.exposure_gap,
        AlertKind::EndDate => c.end_date,
        AlertKind::SampleReached => c.sample_reached,
        _ => false,
    }
}

impl Service {
    /// Runs the health check of one experiment and stores the result.
    ///
    /// A running experiment is read at `now`; with `is_final` the stopped experiment is read at
    /// its `stopped_at`. `None` when the experiment is not in the state the run is for (a stale
    /// job). The metric results and the frozen `final` snapshot are written at
    /// [`Self::refresh_metric_results`].
    pub(crate) async fn run_health(
        &self,
        cx: &Ctx,
        experiment: Uuid,
        is_final: bool,
    ) -> Result<Option<ExperimentHealth>, AbError> {
        self.run_health_as(cx, experiment, is_final, false).await
    }

    /// [`Self::run_health`], with `on_demand` for a person's `:refresh` (its snapshot is an
    /// `on_demand` one, never the decision-grade look).
    async fn run_health_as(
        &self,
        cx: &Ctx,
        experiment: Uuid,
        is_final: bool,
        on_demand: bool,
    ) -> Result<Option<ExperimentHealth>, AbError> {
        // A phase change during the exposure fetch makes the run read again, three times at
        // most; a run that keeps losing the race stores nothing and the next one catches up.
        for _attempt in 0..3 {
            let mut tx = self.begin(cx).await?;
            let seen = fetch(&mut tx, &Which::Id(experiment), false).await;
            let arms = match &seen {
                Ok(row) => variants_of(&mut tx, row.id).await,
                Err(_) => Ok(Vec::new()),
            };
            tx.rollback().await.map_err(unavailable)?;
            let seen = match seen {
                Ok(row) => row,
                Err(AbError::NotFound) => return Ok(None),
                Err(e) => return Err(e),
            };
            let arms: Vec<(String, f64)> = arms?.into_iter().map(|v| (v.key, v.weight)).collect();
            if !eligible(&seen, is_final) {
                return Ok(None);
            }
            let as_of = if is_final {
                seen.stopped_at
                    .ok_or_else(|| unavailable("stopped without stopped_at"))?
            } else {
                cx.now()
            };

            // The exposure store is read outside the transaction; its cutoff is `as_of`.
            let counts = match self
                .deps
                .exposures
                .read(&seen.key(), seen.phase.max(1), seen.unit_type, as_of)
                .await
            {
                Ok(c) => Some(c),
                Err(AbError::MetricsUnavailable) => None,
                Err(e) => return Err(e),
            };
            let subject = |row: &Row, previous_p_min| Subject {
                as_of,
                is_final,
                started_at: row.started_at,
                planned_end_at: row.planned_end_at,
                planned_units_per_arm: row.planned_units_per_arm,
                arms: &arms,
                previous_p_min,
            };
            // Who hears about a mismatch is looked up before the transaction opens.
            let first = compute(&subject(&seen, None), counts.as_ref());
            let reviewers = if first.conditions.srm {
                self.reviewer_group().await?
            } else {
                Vec::new()
            };

            let mut tx = self.begin_write(cx).await?;
            let row = fetch(&mut tx, &Which::Id(experiment), true).await?;
            if !eligible(&row, is_final) {
                tx.rollback().await.map_err(unavailable)?;
                return Ok(None);
            }
            // The counts were read for the phase, unit and arm weights seen before the fetch. If a
            // new phase (or other weights) landed meanwhile they describe the wrong population:
            // nothing is stored from them and the run reads again.
            let locked_arms: Vec<(String, f64)> = variants_of(&mut tx, row.id)
                .await?
                .into_iter()
                .map(|v| (v.key, v.weight))
                .collect();
            if row.phase != seen.phase || row.unit_type != seen.unit_type || locked_arms != arms {
                tx.rollback().await.map_err(unavailable)?;
                continue;
            }
            let previous: Option<serde_json::Value> =
                sqlx::query_scalar("SELECT health FROM experiments.experiment WHERE id = $1")
                    .bind(row.id)
                    .fetch_one(&mut *tx)
                    .await
                    .map_err(unavailable)?;
            let previous_p_min = previous
                .and_then(|v| serde_json::from_value::<Stored>(v).ok())
                .and_then(|s| s.health.srm.map(|m| m.p_min));
            let computed = compute(&subject(&row, previous_p_min), counts.as_ref());
            self.apply_alerts(
                &mut tx,
                &row,
                &computed.conditions,
                &reviewers,
                &computed.health,
            )
            .await?;
            let stored = Stored {
                health: computed.health.clone(),
                daily: counts
                    .as_ref()
                    .map(|c| c.daily.iter().map(StoredDay::from).collect())
                    .unwrap_or_default(),
            };
            sqlx::query(
                "UPDATE experiments.experiment SET health = $2, health_at = $3 WHERE id = $1",
            )
            .bind(row.id)
            .bind(serde_json::to_value(&stored).map_err(unavailable)?)
            .bind(cx.now())
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            let trigger = if is_final {
                SnapshotKind::Final
            } else if on_demand {
                SnapshotKind::OnDemand
            } else {
                SnapshotKind::Scheduled
            };
            self.refresh_metric_results(&mut tx, cx, &row, as_of, trigger, counts.as_ref())
                .await?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(Some(computed.health));
        }
        Ok(None)
    }

    /// Opens the alerts the conditions call for and resolves the ones that cleared. Sample ratio
    /// alerts are resolved only by acknowledgement, and an acknowledged one is not raised again.
    async fn apply_alerts(
        &self,
        tx: &mut Tx,
        row: &Row,
        conditions: &Conditions,
        reviewers: &[Uuid],
        health: &ExperimentHealth,
    ) -> Result<(), AbError> {
        let open: Vec<(Uuid, String)> = sqlx::query(
            "SELECT id, kind FROM experiments.alert WHERE experiment_id = $1 AND resolved_at IS NULL",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .iter()
        .map(|r| Ok((r.try_get(0).map_err(unavailable)?, r.try_get(1).map_err(unavailable)?)))
        .collect::<Result<_, AbError>>()?;
        let now = self.deps.clock.now();
        for kind in MANAGED {
            let current = open
                .iter()
                .find(|(_, k)| k == kind.as_str())
                .map(|(id, _)| *id);
            let want = wanted(conditions, kind);
            match (want, current) {
                (true, None) => {
                    if kind == AlertKind::Srm && self.srm_acknowledged(tx, row.id).await? {
                        continue;
                    }
                    let id = Uuid::now_v7();
                    let detail = serde_json::json!({
                        "forecast_at": health.forecast_at,
                        "srm_p": health.srm.map(|s| s.p),
                        "crossover_rate": health.crossover_rate,
                    });
                    sqlx::query(
                        "INSERT INTO experiments.alert (id, experiment_id, kind, opened_at, detail)
                         VALUES ($1, $2, $3, $4, $5)",
                    )
                    .bind(id)
                    .bind(row.id)
                    .bind(kind.as_str())
                    .bind(now)
                    .bind(&detail)
                    .execute(&mut **tx)
                    .await
                    .map_err(unavailable)?;
                    let recipients = recipients_of(kind, row.owner_id, reviewers);
                    self.emit(
                        tx,
                        "ab.alert.opened",
                        row,
                        row.version,
                        &AlertOpenedV1 {
                            kind,
                            alert_id: id,
                            recipients,
                            forecast_at: (kind == AlertKind::EndDate)
                                .then_some(health.forecast_at)
                                .flatten(),
                        },
                    )
                    .await?;
                }
                (false, Some(id)) if kind != AlertKind::Srm => {
                    sqlx::query("UPDATE experiments.alert SET resolved_at = $2 WHERE id = $1")
                        .bind(id)
                        .bind(now)
                        .execute(&mut **tx)
                        .await
                        .map_err(unavailable)?;
                    self.emit(
                        tx,
                        "ab.alert.resolved",
                        row,
                        row.version,
                        &AlertResolvedV1 {
                            kind,
                            alert_id: id,
                            acknowledged: false,
                        },
                    )
                    .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    async fn srm_acknowledged(&self, tx: &mut Tx, experiment: Uuid) -> Result<bool, AbError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM experiments.alert
                            WHERE experiment_id = $1 AND kind = 'srm' AND ack_at IS NOT NULL)",
        )
        .bind(experiment)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
    }

    /// The scheduled sweep: one health run for every running experiment. Failures of one do not
    /// stop the others; the count of failed runs is returned.
    pub(crate) async fn run_refresh_all(&self, cx: &Ctx) -> Result<u32, AbError> {
        let mut tx = self.begin_write(cx).await?;
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM experiments.experiment
             WHERE status = 'running' AND deleted_at IS NULL ORDER BY number",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut failed = 0;
        for id in ids {
            if let Err(e) = self.run_health(cx, id, false).await {
                // A set purge fence stops the sweep: nothing more is written.
                if matches!(e, AbError::Disabled) {
                    return Err(e);
                }
                tracing::warn!(experiment = %id, error = %e, "ab health run failed");
                failed += 1;
            }
        }
        Ok(failed)
    }

    /// `POST /ab/{key}:refresh`: the health check now, at most once per 10 minutes.
    pub(crate) async fn refresh_now(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<ExperimentHealth, AbError> {
        let (_, seen) = self.pre(cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        if seen.status != ExperimentStatus::Running {
            return Err(AbError::Conflict { existing: None });
        }
        let now = cx.now();
        let mut tx = self.begin_write(cx).await?;
        let taken: Option<Uuid> = sqlx::query_scalar(
            "UPDATE experiments.experiment SET refresh_requested_at = $2
             WHERE id = $1 AND (refresh_requested_at IS NULL OR refresh_requested_at <= $3)
             RETURNING id",
        )
        .bind(seen.id)
        .bind(now)
        .bind(
            Timestamp::from_microsecond(now.as_microsecond() - REFRESH_INTERVAL_MICROS)
                .map_err(unavailable)?,
        )
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        if taken.is_none() {
            let last: Option<Timestamp> = sqlx::query_scalar(
                "SELECT refresh_requested_at FROM experiments.experiment WHERE id = $1",
            )
            .bind(seen.id)
            .fetch_one(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let elapsed = last.map_or(0, |l| now.as_microsecond() - l.as_microsecond());
            let left =
                (REFRESH_INTERVAL_MICROS - elapsed).clamp(1_000_000, REFRESH_INTERVAL_MICROS);
            return Err(AbError::RateLimited {
                retry_after_secs: u64::try_from(left / 1_000_000).unwrap_or(600),
            });
        }
        tx.commit().await.map_err(unavailable)?;
        // The check is the platform's, whoever asked for it.
        let system = Ctx::system("ab.refresh", self.deps.clock.clone());
        self.run_health_as(&system, seen.id, false, true)
            .await?
            .ok_or(AbError::Conflict { existing: None })
    }

    /// `GET /ab/{key}/results`.
    pub(crate) async fn read_results(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<ExperimentResults, AbError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let out = self.results_in(&mut tx, cx, &which).await;
        match out {
            Ok(r) => {
                tx.commit().await.map_err(unavailable)?;
                Ok(r)
            }
            Err(e) => {
                tx.rollback().await.map_err(unavailable)?;
                Err(e)
            }
        }
    }

    /// The decision's frozen decision-grade snapshot (`AbService::decision_snapshot`).
    pub(crate) async fn read_decision_snapshot(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<Option<ResultSnapshot>, AbError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let out = self.decision_snapshot_in(&mut tx, cx, &which).await;
        match out {
            Ok(r) => {
                tx.commit().await.map_err(unavailable)?;
                Ok(r)
            }
            Err(e) => {
                tx.rollback().await.map_err(unavailable)?;
                Err(e)
            }
        }
    }

    async fn decision_snapshot_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: &Which,
    ) -> Result<Option<ResultSnapshot>, AbError> {
        let row = fetch(tx, which, false).await?;
        row.require(cx, Action::Read)?;
        let found = sqlx::query(
            "SELECT s.id, s.kind, s.phase, s.computed_at, s.decision_grade, s.srm_p, s.stats
             FROM experiments.decision d
             JOIN experiments.result_snapshot s ON s.id = d.decision_grade_snapshot_id
             WHERE d.experiment_id = $1 ORDER BY d.decided_at DESC, d.id DESC LIMIT 1",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        let Some(r) = found else { return Ok(None) };
        let kind: String = r.try_get("kind").map_err(unavailable)?;
        Ok(Some(ResultSnapshot {
            id: SnapshotId::from_uuid(r.try_get("id").map_err(unavailable)?),
            kind: SnapshotKind::parse(&kind).ok_or_else(|| unavailable("snapshot kind"))?,
            phase: r.try_get("phase").map_err(unavailable)?,
            computed_at: r.try_get("computed_at").map_err(unavailable)?,
            decision_grade: r.try_get("decision_grade").map_err(unavailable)?,
            srm_p: r.try_get("srm_p").map_err(unavailable)?,
            stats: serde_json::from_value(r.try_get("stats").map_err(unavailable)?)
                .map_err(unavailable)?,
        }))
    }

    async fn results_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        which: &Which,
    ) -> Result<ExperimentResults, AbError> {
        let row = fetch(tx, which, false).await?;
        row.require(cx, Action::Read)?;
        let stored: Option<(Option<serde_json::Value>, Option<Timestamp>)> =
            sqlx::query_as("SELECT health, health_at FROM experiments.experiment WHERE id = $1")
                .bind(row.id)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
        let (health_json, health_at) = stored.unwrap_or((None, None));
        let stored_health = health_json.and_then(|v| serde_json::from_value::<Stored>(v).ok());

        // Newest first; a snapshot is shown while it is the newest to carry some metric.
        let heads = sqlx::query(SNAPSHOT_HEADS_SQL)
            .bind(row.id)
            .bind(row.phase.max(1))
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
        let mut names: Vec<String> = Vec::new();
        let mut kept: Vec<Uuid> = Vec::new();
        for r in &heads {
            let metrics: Vec<String> = serde_json::from_value::<Vec<String>>(
                r.try_get("metric_names").map_err(unavailable)?,
            )
            .map_err(unavailable)?;
            let fresh: Vec<String> = metrics
                .iter()
                .map(|m| m.to_lowercase())
                .filter(|m| !names.contains(m))
                .collect();
            if fresh.is_empty() {
                continue;
            }
            names.extend(fresh);
            kept.push(r.try_get("id").map_err(unavailable)?);
        }
        // The wide stats come only for the kept snapshots, in the order they were kept.
        let rows = if kept.is_empty() {
            Vec::new()
        } else {
            sqlx::query(
                "SELECT id, kind, phase, computed_at, decision_grade, srm_p, stats
                 FROM experiments.result_snapshot WHERE id = ANY($1)",
            )
            .bind(&kept)
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?
        };
        let mut snapshots = Vec::new();
        for id in &kept {
            let r = rows
                .iter()
                .find(|r| r.try_get::<Uuid, _>("id").is_ok_and(|x| x == *id))
                .ok_or_else(|| unavailable("snapshot vanished"))?;
            let stats: ResultStats =
                serde_json::from_value(r.try_get("stats").map_err(unavailable)?)
                    .map_err(unavailable)?;
            let kind: String = r.try_get("kind").map_err(unavailable)?;
            snapshots.push(ResultSnapshot {
                id: SnapshotId::from_uuid(*id),
                kind: SnapshotKind::parse(&kind).ok_or_else(|| unavailable("snapshot kind"))?,
                phase: r.try_get("phase").map_err(unavailable)?,
                computed_at: r.try_get("computed_at").map_err(unavailable)?,
                decision_grade: r.try_get("decision_grade").map_err(unavailable)?,
                srm_p: r.try_get("srm_p").map_err(unavailable)?,
                stats,
            });
        }
        // A person looking at a result is what a later re-plan has to answer for.
        let person = cx.actor().kind() == ActorKind::User && !is_agent(cx);
        if person && !snapshots.is_empty() {
            let ids: Vec<Uuid> = snapshots.iter().map(|s| s.id.as_uuid()).collect();
            sqlx::query("UPDATE experiments.result_snapshot SET viewed_at = $2 WHERE id = ANY($1)")
                .bind(&ids)
                .bind(cx.now())
                .execute(&mut **tx)
                .await
                .map_err(unavailable)?;
        }

        let since = Timestamp::from_microsecond(cx.now().as_microsecond() - RECENT_ALERT_MICROS)
            .map_err(unavailable)?;
        let alerts = sqlx::query(
            "SELECT id, kind, opened_at, resolved_at, ack_by, ack_at, ack_reason
             FROM experiments.alert
             WHERE experiment_id = $1 AND (resolved_at IS NULL OR resolved_at >= $2)
             ORDER BY opened_at DESC, id DESC",
        )
        .bind(row.id)
        .bind(since)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .iter()
        .map(|r| {
            let kind: String = r.try_get("kind").map_err(unavailable)?;
            Ok(Alert {
                id: AlertId::from_uuid(r.try_get("id").map_err(unavailable)?),
                kind: AlertKind::parse(&kind).ok_or_else(|| unavailable("alert kind"))?,
                opened_at: r.try_get("opened_at").map_err(unavailable)?,
                resolved_at: r.try_get("resolved_at").map_err(unavailable)?,
                ack_by: r
                    .try_get::<Option<Uuid>, _>("ack_by")
                    .map_err(unavailable)?
                    .map(UserId::from_uuid),
                ack_at: r.try_get("ack_at").map_err(unavailable)?,
                ack_reason: r.try_get("ack_reason").map_err(unavailable)?,
            })
        })
        .collect::<Result<Vec<_>, AbError>>()?;

        let (health, series) = match stored_health {
            Some(s) => {
                let chart = series(&s.health.arms, &s.daily);
                (Some(s.health), chart)
            }
            None => (None, Vec::new()),
        };
        Ok(ExperimentResults {
            snapshots,
            health,
            health_at,
            alerts,
            series,
        })
    }
}

/// A running experiment is checked on schedule; a stopped one once, for the final run.
fn eligible(row: &Row, is_final: bool) -> bool {
    if is_final {
        row.stopped_at.is_some()
            && matches!(
                row.status,
                ExperimentStatus::Stopped | ExperimentStatus::Decided | ExperimentStatus::Archived
            )
    } else {
        row.status == ExperimentStatus::Running
    }
}

/// Who is told: sample ratio alerts reach the owner and the reviewers, decision and gap alerts
/// the owner; crossover is shown on the page only.
pub(super) fn recipients_of(kind: AlertKind, owner: Uuid, reviewers: &[Uuid]) -> Vec<Uuid> {
    match kind {
        AlertKind::Srm | AlertKind::Guardrail => {
            let mut all = vec![owner];
            all.extend(reviewers.iter().copied().filter(|r| *r != owner));
            all
        }
        AlertKind::ExposureGap | AlertKind::EndDate | AlertKind::SampleReached => vec![owner],
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::SNAPSHOT_HEADS_SQL;

    #[test]
    fn the_snapshot_heads_query_never_selects_the_bare_stats_column() {
        let bare = SNAPSHOT_HEADS_SQL
            .replace("jsonb_path_query_array(stats,", "")
            .contains("stats");
        assert!(!bare, "{SNAPSHOT_HEADS_SQL}");
        assert!(SNAPSHOT_HEADS_SQL.contains("metric_names"));
    }
}
