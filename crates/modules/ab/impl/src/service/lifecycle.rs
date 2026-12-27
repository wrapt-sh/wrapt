//! The lifecycle transitions (plan D3, D4, D5, D6, D15, D21): submit, approve, reject, start,
//! schedule, stop, extend, re-plan, archive and QA, plus the A/A state of a property (D25 O2).
//! Every transition locks the row, checks the version and the status, writes, moves the graph
//! chip, emits its event and commits; other modules are called before the transaction starts.

use serde_json::{Map, Value, json};
use sqlx::Row as _;
use uuid::Uuid;
use wrapt_ab_api::{
    AbError, ArchiveExperiment, Checklist, Experiment, ExperimentApprovedV1, ExperimentArchivedV1,
    ExperimentExtendedV1, ExperimentRejectedV1, ExperimentReplannedV1, ExperimentStartedV1,
    ExperimentStatus, ExperimentStoppedV1, ExperimentSubmittedV1, ExperimentUpdatedV1,
    ExtendExperiment, FieldChange, PropertyAa, PropertyAaStatus, QaCheck, RejectExperiment,
    ReplanExperiment, ReviewState, SetPropertyAa, StopExperiment, StopReason,
};
use wrapt_authz::Action;
use wrapt_core::actor::ActorKind;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_core::{Ctx, FieldError, Timestamp, Version};
use wrapt_db::Tx;
use wrapt_graph::{Access, EntityMetaPatch, LinkDirection, LinkSource, LinksQuery, NewLink};
use wrapt_identity::UserStatus;
use wrapt_jobs::JobDraft;
use wrapt_tasks_api::{TaskStatus, TasksError};

use super::read::{Row, Which, fetch, metrics_of, parse_key, variants_of};
use super::write::{insert_phase, new_salt, targeting_of};
use super::{Service, invalid, is_agent, unavailable};
use crate::checklist::{AaFact, DependencyFact, Facts, VariantFact, checklist, compute};
use crate::jobs::{REFRESH, START_SCHEDULED, StartArgs};
use crate::lifecycle::Verb;
use crate::settings::{AA_POLICY, AaPolicy, REVIEWERS, SELF_APPROVAL, SelfApproval};

const DAY_MICROS: i64 = 86_400_000_000;

fn blocked(pointer: &str, code: &str, message: impl Into<String>) -> FieldError {
    FieldError::new(pointer, code, message)
}

fn micros_later(t: Timestamp, micros: i64) -> Result<Timestamp, AbError> {
    Timestamp::from_microsecond(t.as_microsecond() + micros).map_err(unavailable)
}

/// A person acting for themselves: not an agent, not an integration, not the platform.
fn is_person(cx: &Ctx) -> bool {
    cx.actor().kind() == ActorKind::User && !is_agent(cx)
}

impl Service {
    // ---- shared steps --------------------------------------------------------------------

    pub(super) fn owns(&self, cx: &Ctx, row: &Row) -> bool {
        row.owner_id == cx.principal().user_id.as_uuid()
    }

    pub(super) fn on_acl(&self, cx: &Ctx, row: &Row) -> bool {
        self.owns(cx, row)
            || row
                .acl_principals
                .contains(&cx.principal().user_id.as_uuid())
    }

    /// Authorizes the caller to write the experiment and returns how it is addressed with the
    /// row as first seen. Guests never run lifecycle actions.
    pub(super) async fn pre(&self, cx: &Ctx, key: &str) -> Result<(Which, Row), AbError> {
        self.module_access(cx, Action::Write)?;
        let mut tx = self.begin(cx).await?;
        let seen = self.pre_in(&mut tx, cx, key).await;
        tx.rollback().await.map_err(unavailable)?;
        seen
    }

    /// `pre` in the caller's transaction (the `_tx` variants).
    pub(crate) async fn pre_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
    ) -> Result<(Which, Row), AbError> {
        self.module_access(cx, Action::Write)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        let seen = fetch(tx, &which, false).await?;
        seen.require(cx, Action::Read)?;
        seen.require(cx, Action::Write)?;
        // Decision 13: a change is decided against the target's own project.
        self.authorize_in_project(cx, Action::Write, seen.project_id)
            .await?;
        if cx.principal().role == Role::Guest {
            return Err(AbError::Forbidden);
        }
        Ok((which, seen))
    }

    /// Opens the writing transaction: the row is locked and the expected version checked.
    pub(super) async fn lock(
        &self,
        cx: &Ctx,
        which: &Which,
        expected: Option<Version>,
    ) -> Result<(Tx, Row), AbError> {
        let mut tx = self.begin_write(cx).await?;
        let row = self.lock_in(&mut tx, which, expected).await?;
        Ok((tx, row))
    }

    /// Locks the row in the caller's transaction and checks the expected version.
    pub(crate) async fn lock_in(
        &self,
        tx: &mut Tx,
        which: &Which,
        expected: Option<Version>,
    ) -> Result<Row, AbError> {
        let row = fetch(tx, which, true).await?;
        if expected.is_some_and(|e| e != row.version) {
            return Err(AbError::VersionConflict {
                current: row.version,
            });
        }
        Ok(row)
    }

    /// Bumps the version and the audit columns; returns the new version.
    pub(super) async fn touch(&self, tx: &mut Tx, cx: &Ctx, row: &Row) -> Result<Version, AbError> {
        let version = row
            .version
            .next()
            .ok_or_else(|| unavailable("version exhausted"))?;
        let actor = serde_json::to_value(cx.actor()).map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.experiment SET version = $2, updated_at = $3, updated_by = $4,
                updated_via = $5 WHERE id = $1",
        )
        .bind(row.id)
        .bind(version)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(&actor)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        Ok(version)
    }

    /// The graph chip shows the status.
    pub(super) async fn chip(
        &self,
        tx: &mut Tx,
        id: Uuid,
        status: ExperimentStatus,
    ) -> Result<(), AbError> {
        self.deps
            .graph
            .update_entity(
                tx,
                id,
                EntityMetaPatch {
                    title: None,
                    chip_state: Some(Some(status.as_str().to_owned())),
                    acl: None,
                },
            )
            .await
            .map_err(unavailable)
    }

    /// Whether `id` is a person who can approve a launch: an active, non-system, non-guest user.
    async fn is_approving_person(&self, id: Uuid) -> Result<bool, AbError> {
        let user = self
            .deps
            .identity
            .user(UserId::from_uuid(id))
            .await
            .map_err(unavailable)?;
        Ok(user.is_some_and(|u| {
            u.status == UserStatus::Active && !u.is_system && u.role != Role::Guest
        }))
    }

    /// The active reviewer group: the users named by `ab.reviewers`, or every active admin while
    /// the list is empty (plan D4).
    pub(crate) async fn reviewer_group(&self) -> Result<Vec<Uuid>, AbError> {
        let cx = Ctx::system("ab.reviewers", self.deps.clock.clone());
        let listed = self.deps.settings.get(&REVIEWERS).0;
        let mut out = Vec::new();
        let mut after = None;
        loop {
            let page = self
                .deps
                .identity
                .list_users(&cx, after, 200)
                .await
                .map_err(unavailable)?;
            for u in &page.users {
                if u.status != UserStatus::Active || u.is_system || u.role == Role::Guest {
                    continue;
                }
                let member = if listed.is_empty() {
                    u.role == Role::Admin
                } else {
                    listed.contains(&u.id.as_uuid())
                };
                if member {
                    out.push(u.id.as_uuid());
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(out),
            }
        }
    }

    // ---- the checklist -------------------------------------------------------------------

    /// The facts the checklist reads, gathered in the caller's transaction.
    pub(crate) async fn facts(&self, tx: &mut Tx, row: &Row) -> Result<Facts, AbError> {
        let variants: Vec<VariantFact> = sqlx::query(
            "SELECT key, weight::float8 AS weight, description, cardinality(asset_ids) AS assets,
                    qa_checked_at IS NOT NULL AS qa
             FROM experiments.variant WHERE experiment_id = $1 ORDER BY idx",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .iter()
        .map(|r| {
            let description: String = r.try_get("description").map_err(unavailable)?;
            let assets: i32 = r.try_get("assets").map_err(unavailable)?;
            Ok(VariantFact {
                key: r.try_get("key").map_err(unavailable)?,
                weight: r.try_get("weight").map_err(unavailable)?,
                has_content: !description.trim().is_empty() || assets > 0,
                qa_checked: r.try_get("qa").map_err(unavailable)?,
            })
        })
        .collect::<Result<_, AbError>>()?;

        let metrics = metrics_of(tx, row.id).await?;
        let count = |role| metrics.iter().filter(|m| m.role == role).count();
        let mut problems = Vec::new();
        for m in &metrics {
            if m.free_text {
                if row.results_mode == wrapt_ab_api::ResultsMode::Automatic {
                    problems.push(format!("{} is free text and cannot be computed.", m.name));
                }
                continue;
            }
            let unit = m.unit.as_deref().unwrap_or_default();
            if unit != row.unit_type.as_str() && m.metric_type.as_deref() != Some("ratio") {
                problems.push(format!(
                    "{} is measured per {unit}, not per {}.",
                    m.name, row.unit_type
                ));
            }
        }

        let dependencies = sqlx::query(
            "SELECT e.number, e.status, COALESCE(e.stopped_at, e.planned_end_at) AS end_date
             FROM experiments.dependency d JOIN experiments.experiment e ON e.id = d.starts_after_id
             WHERE d.experiment_id = $1 AND e.deleted_at IS NULL ORDER BY e.number",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .iter()
        .map(|r| {
            let status: String = r.try_get("status").map_err(unavailable)?;
            Ok(DependencyFact {
                key: format!("AB-{}", r.try_get::<i64, _>("number").map_err(unavailable)?),
                concluded: matches!(status.as_str(), "stopped" | "decided" | "archived"),
                end_date: r.try_get("end_date").map_err(unavailable)?,
            })
        })
        .collect::<Result<Vec<_>, AbError>>()?;

        let running_overlaps: Vec<String> = match row.property_id {
            Some(property) => sqlx::query_scalar::<_, i64>(
                "SELECT number FROM experiments.experiment
                 WHERE status = 'running' AND id <> $1 AND property_id = $2 AND surface = $3
                   AND deleted_at IS NULL ORDER BY number",
            )
            .bind(row.id)
            .bind(property)
            .bind(row.surface.as_str())
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|n| format!("AB-{n}"))
            .collect(),
            None => Vec::new(),
        };

        let (passed, waived) = match row.property_id {
            Some(property) => {
                let status: Option<String> = sqlx::query_scalar(
                    "SELECT status FROM experiments.property_aa WHERE property_id = $1",
                )
                .bind(property)
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?;
                (
                    status.as_deref() == Some("passed"),
                    status.as_deref() == Some("waived"),
                )
            }
            None => (false, false),
        };

        Ok(Facts {
            hypothesis: row.hypothesis.clone(),
            primaries: count(wrapt_ab_api::MetricRole::Primary),
            guardrails: count(wrapt_ab_api::MetricRole::Guardrail),
            planned_units: row.planned_units_per_arm,
            end_at: row.planned_end_at,
            variants,
            flag_bound: self.flag_bound_fact(tx, row).await?,
            dependencies,
            start_scheduled: row.start_at.is_some(),
            overlap_ok: row.overlap_ok,
            in_layer: row.layer_id.is_some(),
            running_overlaps,
            metric_problems: problems,
            aa: AaFact {
                policy: self.deps.settings.get(&AA_POLICY),
                property: row.property_slug.clone(),
                passed,
                waived,
            },
            price_change: row.price_change,
            price_signed: row.price_signoff_at.is_some(),
        })
    }

    pub(crate) async fn checklist_of(&self, cx: &Ctx, key: &str) -> Result<Checklist, AbError> {
        self.enabled(cx)?;
        let which = parse_key(key).ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let result = async {
            let row = fetch(&mut tx, &which, false).await?;
            row.require(cx, Action::Read)?;
            self.facts(&mut tx, &row).await
        }
        .await;
        tx.rollback().await.map_err(unavailable)?;
        Ok(checklist(&result?))
    }

    // ---- review --------------------------------------------------------------------------

    pub(crate) async fn submit_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, seen) = self.pre(cx, key).await?;
        if !self.on_acl(cx, &seen) && !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }
        let group = self.reviewer_group().await?;
        let (mut tx, mut row) = self.lock(cx, &which, expected).await?;
        Verb::Submit.admits(row.status)?;
        let facts = self.facts(&mut tx, &row).await?;
        let missing: Vec<FieldError> = compute(&facts)
            .into_iter()
            .filter(|i| i.state == wrapt_ab_api::ChecklistState::Missing)
            .map(|i| {
                FieldError::new(
                    format!("/checklist/{}", i.key),
                    "checklist_missing",
                    i.detail,
                )
            })
            .collect();
        if !missing.is_empty() {
            return Err(AbError::Invalid(missing));
        }
        let by_agent = is_agent(cx);
        // A person's submission is the approval when the owner chose `no_review`; an agent's
        // never is (plan D4).
        let auto = !by_agent
            && is_person(cx)
            && self.deps.settings.get(&SELF_APPROVAL) == SelfApproval::NoReview;
        let actor = cx.actor().user_id().as_uuid();
        sqlx::query(
            "UPDATE experiments.experiment SET status = 'review', review_state = $2,
                rejection_reason = NULL, start_blocked_reason = NULL,
                approved_by = $3, approved_at = $4 WHERE id = $1",
        )
        .bind(row.id)
        .bind(if auto { "approved" } else { "pending" })
        .bind(auto.then_some(actor))
        .bind(auto.then(|| cx.now()))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(&mut tx, cx, &row).await?;
        self.chip(&mut tx, row.id, ExperimentStatus::Review).await?;
        row.status = ExperimentStatus::Review;
        row.review_state = Some(if auto {
            ReviewState::Approved
        } else {
            ReviewState::Pending
        });
        self.emit(
            &mut tx,
            "ab.experiment.submitted",
            &row,
            version,
            &ExperimentSubmittedV1 {
                by_agent,
                reviewers: if auto { Vec::new() } else { group },
            },
        )
        .await?;
        if auto {
            row.approved_by = Some(actor);
            row.approved_at = Some(cx.now());
            self.emit(
                &mut tx,
                "ab.experiment.approved",
                &row,
                version,
                &ExperimentApprovedV1 { approved_by: actor },
            )
            .await?;
            self.schedule_start(&mut tx, &row).await?;
        }
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    pub(crate) async fn approve_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, seen) = self.pre(cx, key).await?;
        // Only a person approves.
        if !is_person(cx) {
            return Err(AbError::Forbidden);
        }
        let group = self.reviewer_group().await?;
        let (mut tx, mut row) = self.lock(cx, &which, expected).await?;
        Verb::Approve.admits(row.status)?;
        if row.review_state != Some(ReviewState::Pending) {
            return Err(AbError::Conflict { existing: None });
        }
        let _ = seen;
        if self.owns(cx, &row) {
            let allowed = match self.deps.settings.get(&SELF_APPROVAL) {
                SelfApproval::AlwaysOther => false,
                SelfApproval::BelowTwoReviewers => group.len() < 2,
                SelfApproval::NoReview => true,
            };
            if !allowed {
                return Err(AbError::Forbidden);
            }
        } else if !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }
        let actor = cx.actor().user_id().as_uuid();
        sqlx::query(
            "UPDATE experiments.experiment SET review_state = 'approved', approved_by = $2,
                approved_at = $3 WHERE id = $1",
        )
        .bind(row.id)
        .bind(actor)
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(&mut tx, cx, &row).await?;
        row.review_state = Some(ReviewState::Approved);
        row.approved_by = Some(actor);
        self.emit(
            &mut tx,
            "ab.experiment.approved",
            &row,
            version,
            &ExperimentApprovedV1 { approved_by: actor },
        )
        .await?;
        self.schedule_start(&mut tx, &row).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    pub(crate) async fn reject_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: RejectExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, seen) = self.pre(cx, key).await?;
        if !self.on_acl(cx, &seen) && !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }
        let reason = input.reason.trim().to_owned();
        if reason.is_empty() {
            return Err(invalid("/reason", "Say why the test goes back to draft."));
        }
        let (mut tx, mut row) = self.lock(cx, &which, expected).await?;
        Verb::Reject.admits(row.status)?;
        sqlx::query(
            "UPDATE experiments.experiment SET status = 'draft', review_state = 'rejected',
                rejection_reason = $2, approved_by = NULL, approved_at = NULL,
                start_blocked_reason = NULL WHERE id = $1",
        )
        .bind(row.id)
        .bind(&reason)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(&mut tx, cx, &row).await?;
        self.chip(&mut tx, row.id, ExperimentStatus::Draft).await?;
        row.status = ExperimentStatus::Draft;
        self.emit(
            &mut tx,
            "ab.experiment.rejected",
            &row,
            version,
            &ExperimentRejectedV1 { reason },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    // ---- start ---------------------------------------------------------------------------

    /// Enqueues the scheduled start of an approved experiment at its `start_at` (one job per
    /// date: a changed date makes the old job a no-op).
    async fn schedule_start(&self, tx: &mut Tx, row: &Row) -> Result<(), AbError> {
        let Some(at) = row.start_at else {
            return Ok(());
        };
        self.enqueue_start(tx, row.id, at).await
    }

    async fn enqueue_start(&self, tx: &mut Tx, id: Uuid, at: Timestamp) -> Result<(), AbError> {
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        jobs.enqueue(
            tx,
            JobDraft::new(
                START_SCHEDULED,
                &StartArgs {
                    experiment_id: id,
                    start_at: at,
                },
            )
            .run_at(at)
            .unique_key(&format!("ab-start:{id}:{}", at.as_microsecond())),
        )
        .await
        .map_err(unavailable)?;
        Ok(())
    }

    /// What stops a start now: no person's approval, an open dependency, a missing checklist
    /// item (the dependency item is covered by the dependency check).
    async fn start_blockers(&self, tx: &mut Tx, row: &Row) -> Result<Vec<FieldError>, AbError> {
        let mut errors = Vec::new();
        let person = match (row.review_state, row.approved_by) {
            (Some(ReviewState::Approved), Some(by)) => self.is_approving_person(by).await?,
            _ => false,
        };
        if !person {
            errors.push(blocked(
                "/approved_by",
                "approval_required",
                "Only a person's approval lets a test start.",
            ));
        }
        let facts = self.facts(tx, row).await?;
        for d in facts.dependencies.iter().filter(|d| !d.concluded) {
            errors.push(blocked(
                "/starts_after",
                "dependency_open",
                format!("{} has not concluded yet.", d.key),
            ));
        }
        for item in compute(&facts) {
            if item.state == wrapt_ab_api::ChecklistState::Missing && item.key != "dependencies" {
                errors.push(blocked(
                    &format!("/checklist/{}", item.key),
                    "checklist_missing",
                    item.detail,
                ));
            }
        }
        errors.extend(self.flag_start_blockers(tx, row).await?);
        Ok(errors)
    }

    /// Starts the row in the caller's transaction: phase 1 with a fresh salt.
    async fn do_start(&self, tx: &mut Tx, cx: &Ctx, row: &mut Row) -> Result<(), AbError> {
        let salt = new_salt();
        let now = cx.now();
        sqlx::query(
            "UPDATE experiments.experiment SET status = 'running', started_at = $2, phase = 1,
                salt = $3, start_blocked_reason = NULL WHERE id = $1",
        )
        .bind(row.id)
        .bind(now)
        .bind(&salt)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        let variants = variants_of(tx, row.id).await?;
        let weights: Map<String, Value> = variants
            .iter()
            .map(|v| (v.key.clone(), json!(v.weight)))
            .collect();
        let targeting = targeting_of(row.audience_id, &row.condition, row.unit_type);
        insert_phase(
            tx,
            row.id,
            1,
            now,
            weights,
            row.coverage,
            &targeting,
            &salt,
            None,
        )
        .await?;
        let version = self.touch(tx, cx, row).await?;
        self.chip(tx, row.id, ExperimentStatus::Running).await?;
        row.status = ExperimentStatus::Running;
        row.phase = 1;
        row.started_at = Some(now);
        // The flag serves the experiment from now on: one rule in its environment.
        self.add_experiment_rule(tx, row).await?;
        self.payload_changed(tx, row.property_id).await?;
        self.emit(
            tx,
            "ab.experiment.started",
            row,
            version,
            &ExperimentStartedV1 {
                phase: 1,
                started_at: now,
                end_at: row.planned_end_at,
            },
        )
        .await
    }

    pub(crate) async fn start_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, _) = self.pre(cx, key).await?;
        // No agent launches a test (PRD 2.4).
        if is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let (mut tx, mut row) = self.lock(cx, &which, expected).await?;
        if !self.owns(cx, &row) && !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }
        Verb::Start.admits(row.status)?;
        if row.review_state != Some(ReviewState::Approved) {
            return Err(AbError::Conflict { existing: None });
        }
        if row.start_at.is_some_and(|at| at > cx.now()) {
            // Scheduled: the job starts it at the date.
            self.schedule_start(&mut tx, &row).await?;
            tx.commit().await.map_err(unavailable)?;
            return self.get_experiment(cx, &row.key()).await;
        }
        let blockers = self.start_blockers(&mut tx, &row).await?;
        if !blockers.is_empty() {
            return Err(AbError::Invalid(blockers));
        }
        self.do_start(&mut tx, cx, &mut row).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    /// The `ab.start_scheduled` job: re-checks every guard; a failed guard leaves the test in
    /// review and records why.
    pub(crate) async fn run_scheduled_start(
        &self,
        cx: &Ctx,
        args: StartArgs,
    ) -> Result<(), AbError> {
        let mut tx = self.begin_write(cx).await?;
        let mut row = match fetch(&mut tx, &Which::Id(args.experiment_id), true).await {
            Ok(row) => row,
            Err(AbError::NotFound) => return Ok(()),
            Err(e) => return Err(e),
        };
        let current = row.status == ExperimentStatus::Review
            && row.review_state == Some(ReviewState::Approved)
            && row.start_at == Some(args.start_at);
        if !current {
            return Ok(());
        }
        if args.start_at > cx.now() {
            // Early (a clock moved back): ask again at the date.
            self.enqueue_start(&mut tx, row.id, args.start_at).await?;
            tx.commit().await.map_err(unavailable)?;
            return Ok(());
        }
        let blockers = self.start_blockers(&mut tx, &row).await?;
        if blockers.is_empty() {
            self.do_start(&mut tx, cx, &mut row).await?;
        } else {
            let why = blockers
                .iter()
                .map(|e| e.message.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            let old = self.stored_blocked_reason(&mut tx, row.id).await?;
            if old.as_deref() != Some(why.as_str()) {
                sqlx::query(
                    "UPDATE experiments.experiment SET start_blocked_reason = $2 WHERE id = $1",
                )
                .bind(row.id)
                .bind(&why)
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
                let version = self.touch(&mut tx, cx, &row).await?;
                let mut changes = std::collections::BTreeMap::new();
                changes.insert(
                    "start_blocked_reason".to_owned(),
                    FieldChange {
                        from: json!(old),
                        to: json!(why),
                    },
                );
                self.emit(
                    &mut tx,
                    "ab.experiment.updated",
                    &row,
                    version,
                    &ExperimentUpdatedV1 { changes },
                )
                .await?;
            }
        }
        tx.commit().await.map_err(unavailable)?;
        Ok(())
    }

    async fn stored_blocked_reason(
        &self,
        tx: &mut Tx,
        id: Uuid,
    ) -> Result<Option<String>, AbError> {
        sqlx::query_scalar("SELECT start_blocked_reason FROM experiments.experiment WHERE id = $1")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)
    }

    // ---- stop, extend, re-plan -----------------------------------------------------------

    /// Stops the row in the caller's transaction; also the path of the kill switch and the
    /// auto-stop. Enqueues the one final refresh and wakes the tests that wait for this one.
    pub(crate) async fn do_stop(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut Row,
        reason: StopReason,
        text: Option<String>,
    ) -> Result<(), AbError> {
        let now = cx.now();
        sqlx::query(
            "UPDATE experiments.experiment SET status = 'stopped', stopped_at = $2,
                stop_reason = $3, stopped_reason_text = $4 WHERE id = $1",
        )
        .bind(row.id)
        .bind(now)
        .bind(reason.as_str())
        .bind(&text)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "UPDATE experiments.phase SET ended_at = $2 WHERE experiment_id = $1 AND ended_at IS NULL",
        )
        .bind(row.id)
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(tx, cx, row).await?;
        self.chip(tx, row.id, ExperimentStatus::Stopped).await?;
        row.status = ExperimentStatus::Stopped;
        row.stop_reason = Some(reason);
        row.stopped_at = Some(now);
        // The experiment's rule becomes a force rule with the control's value (plan D10).
        self.stop_experiment_rule(tx, row, reason, text.as_deref())
            .await?;
        self.payload_changed(tx, row.property_id).await?;
        self.emit(
            tx,
            "ab.experiment.stopped",
            row,
            version,
            &ExperimentStoppedV1 {
                reason,
                reason_text: text,
                origin_task: Some(row.origin_task_key.clone()),
            },
        )
        .await?;
        // The frozen final result (ABT-FR-22) is computed after the transaction commits.
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| unavailable("the jobs registry is not bound"))?;
        jobs.enqueue(
            tx,
            JobDraft::new(REFRESH, &json!({"experiment_id": row.id, "final": true}))
                .unique_key(&format!("ab-final:{}", row.id)),
        )
        .await
        .map_err(unavailable)?;
        // Tests that were waiting for this one try their start again.
        let waiting: Vec<(Uuid, Timestamp)> = sqlx::query(
            "SELECT e.id, e.start_at FROM experiments.dependency d
             JOIN experiments.experiment e ON e.id = d.experiment_id
             WHERE d.starts_after_id = $1 AND e.status = 'review' AND e.review_state = 'approved'
               AND e.start_at IS NOT NULL AND e.deleted_at IS NULL",
        )
        .bind(row.id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?
        .iter()
        .map(|r| {
            Ok((
                r.try_get(0).map_err(unavailable)?,
                r.try_get(1).map_err(unavailable)?,
            ))
        })
        .collect::<Result<_, AbError>>()?;
        for (id, at) in waiting {
            self.enqueue_start(tx, id, at).await?;
        }
        Ok(())
    }

    /// The owner, a reviewer or an admin.
    pub(super) fn owner_or_reviewer(&self, cx: &Ctx, row: &Row) -> Result<(), AbError> {
        if self.owns(cx, row) || self.is_reviewer(cx.principal()) {
            Ok(())
        } else {
            Err(AbError::Forbidden)
        }
    }

    pub(crate) async fn stop_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: StopExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let mut tx = self.begin_write(cx).await?;
        self.stop_tx(&mut tx, cx, key, input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, key).await
    }

    /// `stop_experiment` in the caller's transaction; returns the new version.
    pub(crate) async fn stop_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: StopExperiment,
        expected: Option<Version>,
    ) -> Result<Version, AbError> {
        let (which, _) = self.pre_in(tx, cx, key).await?;
        let mut row = self.lock_in(tx, &which, expected).await?;
        self.owner_or_reviewer(cx, &row)?;
        Verb::Stop.admits(row.status)?;
        let text = input
            .text
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        self.do_stop(tx, cx, &mut row, input.reason, text).await?;
        sqlx::query_scalar("SELECT version FROM experiments.experiment WHERE id = $1")
            .bind(row.id)
            .fetch_one(&mut **tx)
            .await
            .map_err(unavailable)
    }

    pub(crate) async fn extend_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: ExtendExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let mut tx = self.begin_write(cx).await?;
        self.extend_tx(&mut tx, cx, key, input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, key).await
    }

    /// `extend_experiment` in the caller's transaction; returns the new version.
    pub(crate) async fn extend_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: ExtendExperiment,
        expected: Option<Version>,
    ) -> Result<Version, AbError> {
        let (which, _) = self.pre_in(tx, cx, key).await?;
        let row = self.lock_in(tx, &which, expected).await?;
        self.owner_or_reviewer(cx, &row)?;
        Verb::Extend.admits(row.status)?;
        let reason = input.reason.trim().to_owned();
        let mut errors = Vec::new();
        if reason.is_empty() {
            errors.push(blocked(
                "/reason",
                "invalid_value",
                "Say why the end moves.",
            ));
        }
        if input.end_at <= cx.now() || row.planned_end_at.is_some_and(|end| input.end_at <= end) {
            errors.push(blocked(
                "/end_at",
                "invalid_value",
                "The new end must be in the future and later than the current end.",
            ));
        }
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        sqlx::query("UPDATE experiments.experiment SET planned_end_at = $2 WHERE id = $1")
            .bind(row.id)
            .bind(input.end_at)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let version = self.touch(tx, cx, &row).await?;
        self.emit(
            tx,
            "ab.experiment.extended",
            &row,
            version,
            &ExperimentExtendedV1 {
                from_end_at: row.planned_end_at,
                to_end_at: input.end_at,
                reason,
            },
        )
        .await?;
        Ok(version)
    }

    pub(crate) async fn replan_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: ReplanExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let mut tx = self.begin_write(cx).await?;
        self.replan_tx(&mut tx, cx, key, input, expected).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, key).await
    }

    /// `replan_experiment` in the caller's transaction; returns the new version.
    pub(crate) async fn replan_tx(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        key: &str,
        input: ReplanExperiment,
        expected: Option<Version>,
    ) -> Result<Version, AbError> {
        let (which, _) = self.pre_in(tx, cx, key).await?;
        let row = self.lock_in(tx, &which, expected).await?;
        self.owner_or_reviewer(cx, &row)?;
        Verb::Replan.admits(row.status)?;
        let reason = input.reason.trim().to_owned();
        let mut errors = Vec::new();
        if input.planned_units_per_arm <= 0 {
            errors.push(blocked(
                "/planned_units_per_arm",
                "invalid_value",
                "Planned units are above 0.",
            ));
        }
        if reason.is_empty() {
            errors.push(blocked(
                "/reason",
                "invalid_value",
                "Say why the plan changes.",
            ));
        }
        if !errors.is_empty() {
            return Err(AbError::Invalid(errors));
        }
        // After a decision-grade result the plan is closed (ADR-0072 section 6).
        let closed: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM experiments.result_snapshot WHERE experiment_id = $1 AND decision_grade LIMIT 1",
        )
        .bind(row.id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if closed.is_some() {
            return Err(AbError::Conflict { existing: None });
        }
        let viewed: Option<Timestamp> = sqlx::query_scalar(
            "SELECT max(viewed_at) FROM experiments.result_snapshot WHERE experiment_id = $1",
        )
        .bind(row.id)
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query(
            "INSERT INTO experiments.replan (id, experiment_id, declared_at, declared_by, old_units,
                new_units, reason, last_snapshot_viewed_at) VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(row.id)
        .bind(cx.now())
        .bind(cx.actor().user_id().as_uuid())
        .bind(row.planned_units_per_arm)
        .bind(input.planned_units_per_arm)
        .bind(&reason)
        .bind(viewed)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        sqlx::query("UPDATE experiments.experiment SET planned_units_per_arm = $2 WHERE id = $1")
            .bind(row.id)
            .bind(input.planned_units_per_arm)
            .execute(&mut **tx)
            .await
            .map_err(unavailable)?;
        let version = self.touch(tx, cx, &row).await?;
        self.emit(
            tx,
            "ab.experiment.replanned",
            &row,
            version,
            &ExperimentReplannedV1 {
                from_units_per_arm: row.planned_units_per_arm,
                to_units_per_arm: input.planned_units_per_arm,
                reason,
                after_view: viewed.is_some(),
            },
        )
        .await?;
        Ok(version)
    }

    // ---- QA ------------------------------------------------------------------------------

    pub(crate) async fn qa_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: QaCheck,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, seen) = self.pre(cx, key).await?;
        if !self.on_acl(cx, &seen) && !self.is_reviewer(cx.principal()) {
            return Err(AbError::Forbidden);
        }
        let (mut tx, row) = self.lock(cx, &which, expected).await?;
        if !matches!(
            row.status,
            ExperimentStatus::Draft | ExperimentStatus::Review | ExperimentStatus::Running
        ) {
            return Err(AbError::Conflict { existing: None });
        }
        let current: Option<bool> = sqlx::query_scalar(
            "SELECT qa_checked_at IS NOT NULL FROM experiments.variant WHERE experiment_id = $1 AND key = $2",
        )
        .bind(row.id)
        .bind(&input.variant_key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(unavailable)?;
        let Some(current) = current else {
            return Err(invalid(
                "/variant_key",
                "The experiment has no such variant.",
            ));
        };
        if current == input.checked {
            tx.rollback().await.map_err(unavailable)?;
            return self.get_experiment(cx, &row.key()).await;
        }
        sqlx::query(
            "UPDATE experiments.variant SET qa_checked_at = $3, qa_checked_by = $4
             WHERE experiment_id = $1 AND key = $2",
        )
        .bind(row.id)
        .bind(&input.variant_key)
        .bind(input.checked.then(|| cx.now()))
        .bind(input.checked.then(|| cx.actor().user_id().as_uuid()))
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(&mut tx, cx, &row).await?;
        let mut changes = std::collections::BTreeMap::new();
        changes.insert(
            format!("qa_checked.{}", input.variant_key),
            FieldChange {
                from: json!(current),
                to: json!(input.checked),
            },
        );
        self.emit(
            &mut tx,
            "ab.experiment.updated",
            &row,
            version,
            &ExperimentUpdatedV1 { changes },
        )
        .await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    // ---- archive -------------------------------------------------------------------------

    /// Archives the row in the caller's transaction (a decided test, or a draft or review whose
    /// origin task was deleted).
    async fn do_archive(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        row: &mut Row,
        waived: Option<String>,
    ) -> Result<(), AbError> {
        sqlx::query(
            "UPDATE experiments.experiment SET status = 'archived', archived_at = $2,
                removal_waived_reason = COALESCE($3, removal_waived_reason) WHERE id = $1",
        )
        .bind(row.id)
        .bind(cx.now())
        .bind(&waived)
        .execute(&mut **tx)
        .await
        .map_err(unavailable)?;
        let version = self.touch(tx, cx, row).await?;
        self.chip(tx, row.id, ExperimentStatus::Archived).await?;
        row.status = ExperimentStatus::Archived;
        self.drop_experiment_rule(tx, row.id).await?;
        self.payload_changed(tx, row.property_id).await?;
        self.emit(
            tx,
            "ab.experiment.archived",
            row,
            version,
            &ExperimentArchivedV1 {},
        )
        .await
    }

    pub(crate) async fn archive_experiment(
        &self,
        cx: &Ctx,
        key: &str,
        input: ArchiveExperiment,
        expected: Option<Version>,
    ) -> Result<Experiment, AbError> {
        let (which, seen) = self.pre(cx, key).await?;
        self.owner_or_reviewer(cx, &seen)?;
        // The removal task is read before the transaction: closed (done, canceled or gone)
        // satisfies the rule, an open one blocks it.
        let removal_open = match seen.removal_task_key.as_deref() {
            // Without Tasks the removal task cannot be read: it counts as open, so archiving
            // needs a waiver (an archived test keeps working otherwise).
            Some(task) => match self.deps.tasks.get() {
                Some(tasks) => {
                    let system = Ctx::system("ab.archive", self.deps.clock.clone());
                    match tasks.get(&system, task).await {
                        Ok(t) => !matches!(t.status, TaskStatus::Done | TaskStatus::Canceled),
                        Err(TasksError::NotFound) => false,
                        Err(_) => return Err(AbError::Unavailable),
                    }
                }
                None => true,
            },
            None => true,
        };
        let given = input.waive_reason.is_some();
        let waiver = input
            .waive_reason
            .map(|w| w.trim().to_owned())
            .filter(|w| !w.is_empty());
        if given && waiver.is_none() {
            return Err(invalid("/waive_reason", "A waiver needs a reason."));
        }
        let (mut tx, mut row) = self.lock(cx, &which, expected).await?;
        Verb::Archive.admits(row.status)?;
        let waived = if removal_open || row.removal_task_key.is_none() {
            match waiver {
                Some(w) => Some(w),
                None if row.removal_task_key.is_some() => {
                    return Err(invalid(
                        "/removal_task",
                        "The flag-removal task is still open; close it or waive it with a reason.",
                    ));
                }
                None => {
                    return Err(invalid(
                        "/waive_reason",
                        "Close the flag-removal task or waive it with a reason.",
                    ));
                }
            }
        } else {
            None
        };
        self.do_archive(&mut tx, cx, &mut row, waived).await?;
        tx.commit().await.map_err(unavailable)?;
        self.get_experiment(cx, &row.key()).await
    }

    /// The `ab.archive_due` job: decided tests whose flag was archived 30 days ago.
    pub(crate) async fn run_archive_due(&self, cx: &Ctx) -> Result<u32, AbError> {
        let cutoff = micros_later(cx.now(), -30 * DAY_MICROS)?;
        let mut tx = self.begin_write(cx).await?;
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT e.id FROM experiments.experiment e JOIN experiments.flag f ON f.id = e.flag_id
             WHERE e.status = 'decided' AND e.deleted_at IS NULL AND f.archived_at IS NOT NULL
               AND f.archived_at <= $1 ORDER BY e.number",
        )
        .bind(cutoff)
        .fetch_all(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.rollback().await.map_err(unavailable)?;
        let mut done = 0;
        for id in due {
            let mut tx = self.begin_write(cx).await?;
            let mut row = match fetch(&mut tx, &Which::Id(id), true).await {
                Ok(row) => row,
                Err(AbError::NotFound) => continue,
                Err(e) => return Err(e),
            };
            if row.status != ExperimentStatus::Decided {
                continue;
            }
            self.do_archive(
                &mut tx,
                cx,
                &mut row,
                Some("The flag was archived 30 days ago.".to_owned()),
            )
            .await?;
            tx.commit().await.map_err(unavailable)?;
            done += 1;
        }
        Ok(done)
    }

    // ---- consumers -----------------------------------------------------------------------

    /// `tasks.task.deleted`: drafts and reviews whose origin was deleted are archived; running
    /// and later tests keep the task's key as a tombstone.
    pub(crate) async fn apply_task_deleted(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        task_id: Uuid,
    ) -> Result<(), AbError> {
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM experiments.experiment WHERE origin_task_id = $1 AND deleted_at IS NULL ORDER BY number",
        )
        .bind(task_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        for id in ids {
            let mut row = fetch(tx, &Which::Id(id), true).await?;
            match row.status {
                ExperimentStatus::Draft | ExperimentStatus::Review => {
                    self.do_archive(tx, cx, &mut row, None).await?;
                }
                _ if row.tombstone_origin_ref.is_none() => {
                    sqlx::query(
                        "UPDATE experiments.experiment SET tombstone_origin_ref = origin_task_key WHERE id = $1",
                    )
                    .bind(row.id)
                    .execute(&mut **tx)
                    .await
                    .map_err(unavailable)?;
                    let version = self.touch(tx, cx, &row).await?;
                    let mut changes = std::collections::BTreeMap::new();
                    changes.insert(
                        "tombstone_origin_ref".to_owned(),
                        FieldChange {
                            from: Value::Null,
                            to: json!(row.origin_task_key),
                        },
                    );
                    self.emit(
                        tx,
                        "ab.experiment.updated",
                        &row,
                        version,
                        &ExperimentUpdatedV1 { changes },
                    )
                    .await?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// `meetings.meeting.summarized`: every experiment the meeting mentions gets a
    /// `discussed_in` link to it (ABT-FR-09). Linking again changes nothing.
    pub(crate) async fn apply_meeting_summarized(
        &self,
        tx: &mut Tx,
        meeting: Uuid,
    ) -> Result<(), AbError> {
        let system = wrapt_core::Principal::system();
        let mut after = None;
        loop {
            let page = match self
                .deps
                .graph
                .links(
                    tx,
                    &system,
                    meeting,
                    &LinksQuery {
                        direction: LinkDirection::Out,
                        kind: Some("mentions".to_owned()),
                        prefix: Some(wrapt_ab_api::EXPERIMENT),
                        after,
                        limit: LinksQuery::MAX_LIMIT,
                        ..Default::default()
                    },
                )
                .await
            {
                Ok(page) => page,
                // The meeting is gone: nothing to link.
                Err(wrapt_graph::GraphError::NotFound) => return Ok(()),
                Err(e) => return Err(unavailable(e)),
            };
            for item in &page.items {
                match self
                    .deps
                    .graph
                    .link(
                        tx,
                        Access::System,
                        NewLink {
                            from: item.other.id,
                            to: meeting,
                            kind: "discussed_in".to_owned(),
                            source: LinkSource::System,
                            anchor: None,
                        },
                    )
                    .await
                {
                    Ok(_) => {}
                    // An experiment that went away meanwhile is skipped.
                    Err(
                        wrapt_graph::GraphError::NotFound
                        | wrapt_graph::GraphError::InvalidState(_),
                    ) => {}
                    Err(e) => return Err(unavailable(e)),
                }
            }
            match page.next {
                Some(next) => after = Some(next),
                None => return Ok(()),
            }
        }
    }

    // ---- the A/A state of a property -----------------------------------------------------

    pub(crate) async fn get_property_aa(
        &self,
        cx: &Ctx,
        property: &str,
    ) -> Result<PropertyAa, AbError> {
        self.module_access(cx, Action::Read)?;
        let info = self
            .deps
            .properties
            .get(cx, property)
            .await?
            .filter(|p| Self::check_visible(cx, p.project_id).is_ok())
            .ok_or(AbError::NotFound)?;
        let mut tx = self.begin(cx).await?;
        let found = sqlx::query(
            "SELECT status, waiver_reason, by, at FROM experiments.property_aa WHERE property_id = $1",
        )
        .bind(info.id)
        .fetch_optional(&mut *tx)
        .await;
        tx.rollback().await.map_err(unavailable)?;
        let Some(r) = found.map_err(unavailable)? else {
            return Ok(PropertyAa {
                property: info.slug,
                status: PropertyAaStatus::NotRun,
                waiver_reason: None,
                by: None,
                at: None,
            });
        };
        let status: String = r.try_get("status").map_err(unavailable)?;
        Ok(PropertyAa {
            property: info.slug,
            status: PropertyAaStatus::parse(&status).ok_or_else(|| unavailable("bad aa status"))?,
            waiver_reason: r.try_get("waiver_reason").map_err(unavailable)?,
            by: r
                .try_get::<Option<Uuid>, _>("by")
                .map_err(unavailable)?
                .map(UserId::from_uuid),
            at: r.try_get("at").map_err(unavailable)?,
        })
    }

    pub(crate) async fn put_property_aa(
        &self,
        cx: &Ctx,
        property: &str,
        input: SetPropertyAa,
    ) -> Result<PropertyAa, AbError> {
        self.module_access(cx, Action::Write)?;
        if !self.is_reviewer(cx.principal()) || is_agent(cx) {
            return Err(AbError::Forbidden);
        }
        let info = self
            .deps
            .properties
            .get(cx, property)
            .await?
            .filter(|p| Self::check_visible(cx, p.project_id).is_ok())
            .ok_or(AbError::NotFound)?;
        self.authorize_in_project(cx, Action::Write, info.project_id)
            .await?;
        let reason = input
            .reason
            .map(|r| r.trim().to_owned())
            .filter(|r| !r.is_empty());
        if input.status == PropertyAaStatus::Waived {
            if self.deps.settings.get(&AA_POLICY) == AaPolicy::Mandatory {
                return Err(invalid(
                    "/status",
                    "The A/A policy is mandatory; a waiver is not allowed.",
                ));
            }
            if reason.is_none() {
                return Err(invalid("/reason", "A waiver needs a reason."));
            }
        }
        let waiver = (input.status == PropertyAaStatus::Waived)
            .then_some(reason)
            .flatten();
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "INSERT INTO experiments.property_aa (property_id, status, waiver_reason, by, at)
             VALUES ($1, $2, $3, $4, $5)
             ON CONFLICT (property_id) DO UPDATE SET status = EXCLUDED.status,
                waiver_reason = EXCLUDED.waiver_reason, by = EXCLUDED.by, at = EXCLUDED.at",
        )
        .bind(info.id)
        .bind(input.status.as_str())
        .bind(&waiver)
        .bind(cx.actor().user_id().as_uuid())
        .bind(cx.now())
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        self.get_property_aa(cx, property).await
    }
}
