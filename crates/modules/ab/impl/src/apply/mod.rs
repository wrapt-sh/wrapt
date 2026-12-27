//! The A/B tests proposal handler (plan D19, module author guide section 5):
//! `ab.change` carries an agent's extend, re-plan, stop, decision, flag-rule or flag-state change.
//!
//! Every `validate` answers `policy_floor: Some(PolicyFloor::Review)`: whatever the agent's
//! `ab:write` policy says (`direct`, `direct_above`) and however the proposal reached the shell,
//! including the generic review API, a person approves it. Apply runs the same service operation
//! as REST, as the approving person, under the module's ledger row of `(proposal, operation)`: a
//! recorded result is returned first, a fenced generation is refused, and the change and the
//! result are written in one transaction: the service's `_tx` variants take the
//! ledger transaction, so a crash leaves either both or neither, and `settle` never reports
//! `NotApplied` for a change that is live.

mod ledger;

use std::sync::Arc;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use wrapt_ab_api::{
    AbError, AbService, DecideExperiment, Experiment, ExperimentStatus, ExtendExperiment, Flag,
    FlagRuleKind, FlagsService, KillFlag, NewFlagRule, ReplanExperiment, RestoreFlag, SetFlagRules,
    StopExperiment,
};
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Version};
use wrapt_db::Tx;
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffRow, DiffValueType,
    Operation, PolicyFloor, ProposalClass, ProposalId, ProposalView, RevertCall, Reverted,
    SettleError, Settled, Validated,
};

use crate::{LateAb, SCHEMA, service::Service};

/// A change to an experiment or a flag, proposed by an agent.
pub const CHANGE_KIND: &str = "ab.change";

/// The A/B tests proposal kinds over one late dependency cell.
#[must_use]
pub fn apply_handlers(late: &LateAb) -> Vec<Arc<dyn ApplyHandler>> {
    vec![Arc::new(Handler { late: late.clone() })]
}

struct Handler {
    late: LateAb,
}

// ------------------------------------------------------------------------------- the payload

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ChangeOp {
    Extend,
    Replan,
    Stop,
    Decide,
    FlagRules,
    FlagState,
}

impl ChangeOp {
    const fn is_flag(self) -> bool {
        matches!(self, Self::FlagRules | Self::FlagState)
    }
}

#[derive(Debug, Deserialize)]
struct Payload {
    op: ChangeOp,
    #[serde(default)]
    input: Value,
}

#[derive(Debug, Deserialize)]
struct RulesInput {
    environment: String,
    rules: Vec<NewFlagRule>,
    #[serde(default)]
    reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum StateAction {
    Kill,
    Restore,
}

#[derive(Debug, Deserialize)]
struct StateInput {
    action: StateAction,
    environment: String,
    #[serde(default)]
    value: Option<Value>,
    #[serde(default)]
    reason: Option<String>,
}

/// The typed change, parsed once.
enum Change {
    Extend(ExtendExperiment),
    Replan(ReplanExperiment),
    Stop(StopExperiment),
    Decide(DecideExperiment),
    Rules(RulesInput),
    State(StateInput),
}

fn refused(code: ErrorCode, message: &str) -> ApplyError {
    ApplyError::Refused {
        code,
        message: message.into(),
    }
}

fn invalid(message: &str) -> ApplyError {
    refused(ErrorCode::ValidationFailed, message)
}

fn unknown() -> ApplyError {
    ApplyError::Unknown("the A/B tests operation could not be confirmed".into())
}

fn stale(current: Version) -> ApplyError {
    ApplyError::Stale {
        current: json!({"version": current}),
    }
}

fn from_ab(error: AbError, reverting: bool) -> ApplyError {
    match error {
        // A dependency failed, possibly after the commit: the result is uncertain.
        AbError::Unavailable => unknown(),
        AbError::VersionConflict { current } if reverting => ApplyError::Conflict {
            current: json!({"version": current}),
        },
        AbError::VersionConflict { current } => stale(current),
        AbError::Invalid(errors) => invalid(
            &errors
                .iter()
                .map(|e| format!("{}: {}", e.pointer, e.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        other => refused(other.error_code(), &other.to_string()),
    }
}

fn attempt(n: Attempt) -> i64 {
    i64::try_from(n.0).unwrap_or(i64::MAX)
}

fn payload(view: &ProposalView) -> Result<(Payload, Change), ApplyError> {
    let payload: Payload = serde_json::from_value(view.payload.clone())
        .map_err(|_| invalid("the proposal payload is invalid"))?;
    let input = payload.input.clone();
    let bad = |e: serde_json::Error| invalid(&format!("the change is invalid: {e}"));
    let change = match payload.op {
        ChangeOp::Extend => Change::Extend(serde_json::from_value(input).map_err(bad)?),
        ChangeOp::Replan => Change::Replan(serde_json::from_value(input).map_err(bad)?),
        ChangeOp::Stop => Change::Stop(serde_json::from_value(input).map_err(bad)?),
        ChangeOp::Decide => Change::Decide(serde_json::from_value(input).map_err(bad)?),
        ChangeOp::FlagRules => Change::Rules(serde_json::from_value(input).map_err(bad)?),
        ChangeOp::FlagState => Change::State(serde_json::from_value(input).map_err(bad)?),
    };
    Ok((payload, change))
}

/// The target's key, `AB-n` or `FF-n`.
fn target(view: &ProposalView, op: ChangeOp) -> Result<String, ApplyError> {
    let key = view
        .target
        .as_ref()
        .map(|t| t.reference.to_string())
        .ok_or_else(|| invalid("the proposal has no target"))?;
    let want = if op.is_flag() { "FF-" } else { "AB-" };
    if key.starts_with(want) {
        Ok(key)
    } else {
        Err(invalid("the target does not fit the change"))
    }
}

fn base_version(view: &ProposalView) -> Result<Version, ApplyError> {
    view.base_version
        .or_else(|| {
            view.payload
                .get("base_version")
                .and_then(Value::as_i64)
                .and_then(|v| Version::try_from(v).ok())
        })
        .ok_or_else(|| refused(ErrorCode::PreconditionRequired, "base_version is required"))
}

// ------------------------------------------------------------------------------- state views

/// The hand-written rules of one environment, as `NewFlagRule`s.
fn hand_rules(flag: &Flag, environment: &str) -> Vec<NewFlagRule> {
    flag.environments
        .iter()
        .find(|e| e.environment == environment)
        .map(|e| {
            e.rules
                .iter()
                .filter(|r| r.id != "kill" && r.kind != FlagRuleKind::Experiment)
                .filter_map(|r| {
                    Some(NewFlagRule {
                        kind: r.kind,
                        condition: r.condition.clone(),
                        value: r.value.clone()?,
                        coverage: r.coverage,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn killed_in(flag: &Flag, environment: &str) -> bool {
    flag.environments
        .iter()
        .find(|e| e.environment == environment)
        .is_some_and(|e| e.killed)
}

fn decision_label(e: &Experiment) -> Value {
    e.decision.as_ref().map_or(Value::Null, |d| {
        json!(match &d.variant_key {
            Some(v) => format!("{} {v}", d.outcome.as_str()),
            None => d.outcome.as_str().to_owned(),
        })
    })
}

/// The values the change would overwrite, by the field names `validate` reports.
fn current_values(change: &Change, e: Option<&Experiment>, f: Option<&Flag>) -> Map<String, Value> {
    let mut m = Map::new();
    match (change, e, f) {
        (Change::Extend(_), Some(e), _) => {
            m.insert("end_at".into(), json!(e.end_at));
        }
        (Change::Replan(_), Some(e), _) => {
            m.insert(
                "planned_units_per_arm".into(),
                json!(e.planned_units_per_arm),
            );
        }
        (Change::Stop(_), Some(e), _) => {
            m.insert("status".into(), json!(e.status));
        }
        (Change::Decide(_), Some(e), _) => {
            m.insert("status".into(), json!(e.status));
            m.insert("decision".into(), decision_label(e));
        }
        (Change::Rules(r), _, Some(f)) => {
            m.insert(
                "rules".into(),
                serde_json::to_value(hand_rules(f, &r.environment)).unwrap_or(Value::Null),
            );
        }
        (Change::State(s), _, Some(f)) => {
            m.insert("killed".into(), json!(killed_in(f, &s.environment)));
        }
        _ => {}
    }
    m
}

fn fields_of(change: &Change) -> Vec<String> {
    match change {
        Change::Extend(_) => vec!["end_at".into()],
        Change::Replan(_) => vec!["planned_units_per_arm".into()],
        Change::Stop(_) => vec!["status".into()],
        Change::Decide(_) => vec!["status".into(), "decision".into()],
        Change::Rules(_) => vec!["rules".into()],
        Change::State(_) => vec!["killed".into()],
    }
}

/// A one-line summary of the newest primary result, for the reviewer.
fn result_line(results: &wrapt_ab_api::ExperimentResults) -> String {
    let primary = results
        .snapshots
        .iter()
        .find_map(|s| s.stats.primary.as_ref().map(|p| (s, p)));
    match primary {
        None => "No result yet".into(),
        Some((snapshot, p)) => format!(
            "{} (arm {}): lift {:+.1}%, 95% interval {:+.1}% to {:+.1}%, {}",
            p.metric,
            p.variant_key,
            p.lift * 100.0,
            p.ci_low * 100.0,
            p.ci_high * 100.0,
            if snapshot.decision_grade {
                "decision-grade"
            } else {
                "interim"
            }
        ),
    }
}

// ------------------------------------------------------------------------------- the handler

enum Run {
    Replayed(Value),
    Fenced,
}

/// Proposals whose next apply or revert fails after the change and before the ledger record: the
/// test hook of `wrapt_ab::testing::fail_apply_after_change`, one shot per armed id.
static FAIL_AFTER_CHANGE: std::sync::Mutex<Vec<uuid::Uuid>> = std::sync::Mutex::new(Vec::new());

pub(crate) fn arm_failpoint(proposal: uuid::Uuid) {
    FAIL_AFTER_CHANGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(proposal);
}

fn failpoint_hit(proposal: uuid::Uuid) -> bool {
    let mut armed = FAIL_AFTER_CHANGE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    armed
        .iter()
        .position(|p| *p == proposal)
        .map(|i| armed.swap_remove(i))
        .is_some()
}

impl Handler {
    fn service(&self) -> Result<Service, ApplyError> {
        self.late
            .deps()
            .cloned()
            .map(Service::new)
            .ok_or_else(unknown)
    }

    /// Runs `change` under the ledger row of `(proposal, operation)`, in the ledger transaction:
    /// lock the row, run the change, record the result, one commit.
    async fn ledgered<T>(
        &self,
        s: &Service,
        cx: &Ctx,
        proposal: ProposalId,
        op: &'static str,
        generation: Attempt,
        change: impl AsyncFnOnce(&mut Tx) -> Result<T, ApplyError>,
    ) -> Result<T, ApplyError>
    where
        T: serde::Serialize + serde::de::DeserializeOwned,
    {
        let id = proposal.as_uuid();
        let through = attempt(generation);
        let mut tx = Tx::begin(&s.deps.db, SCHEMA, cx)
            .await
            .map_err(|_| unknown())?;
        // A plugin purge in progress: nothing is changed; the outcome stays unknown (PL7).
        if crate::fence::ensure_open(&mut tx).await.is_err() {
            let _ = tx.rollback().await;
            return Err(unknown());
        }
        let Ok((fence, result)) = ledger::lock(&mut tx, id, op).await else {
            let _ = tx.rollback().await;
            return Err(unknown());
        };
        let run = if let Some(result) = result {
            Run::Replayed(result)
        } else if through <= fence {
            Run::Fenced
        } else {
            match change(&mut tx).await {
                Ok(done) => {
                    if failpoint_hit(id) {
                        // Dropping the transaction rolls the change back with the ledger row.
                        return Err(unknown());
                    }
                    let value = serde_json::to_value(&done).map_err(|_| unknown())?;
                    if ledger::record(&mut tx, id, op, &value).await.is_err() {
                        return Err(unknown());
                    }
                    tx.commit().await.map_err(|_| unknown())?;
                    return Ok(done);
                }
                Err(e) => {
                    let _ = tx.rollback().await;
                    return Err(e);
                }
            }
        };
        let _ = tx.rollback().await;
        match run {
            Run::Replayed(value) => serde_json::from_value(value).map_err(|_| unknown()),
            Run::Fenced => Err(ApplyError::Fenced),
        }
    }

    async fn read_experiment(
        &self,
        s: &Service,
        cx: &Ctx,
        key: &str,
    ) -> Result<Experiment, ApplyError> {
        AbService::get(s, cx, key)
            .await
            .map_err(|e| from_ab(e, false))
    }

    async fn read_flag(&self, s: &Service, cx: &Ctx, key: &str) -> Result<Flag, ApplyError> {
        FlagsService::get_flag(s, cx, key)
            .await
            .map_err(|e| from_ab(e, false))
    }

    /// The write the change stands for, through the service path REST uses, in the ledger
    /// transaction `tx`.
    async fn perform(
        &self,
        s: &Service,
        cx: &Ctx,
        tx: &mut Tx,
        key: &str,
        base: Version,
        change: Change,
    ) -> Result<Applied, ApplyError> {
        let err = |e| from_ab(e, false);
        let expected = Some(base);
        let (version, inverse) = match change {
            Change::Extend(input) => {
                let before = self.read_experiment(s, cx, key).await?;
                let version = s
                    .extend_tx(tx, cx, key, input, expected)
                    .await
                    .map_err(err)?;
                (version, json!({"before": {"end_at": before.end_at}}))
            }
            Change::Replan(input) => {
                let before = self.read_experiment(s, cx, key).await?;
                let version = s
                    .replan_tx(tx, cx, key, input, expected)
                    .await
                    .map_err(err)?;
                (
                    version,
                    json!({"before": {"planned_units_per_arm": before.planned_units_per_arm}}),
                )
            }
            Change::Stop(input) => {
                let before = self.read_experiment(s, cx, key).await?;
                let version = s.stop_tx(tx, cx, key, input, expected).await.map_err(err)?;
                (version, json!({"before": {"status": before.status}}))
            }
            Change::Decide(input) => {
                let before = self.read_experiment(s, cx, key).await?;
                // The follow-up tasks are created by the `ab.decision_follow_ups` job this
                // enqueues in the same transaction.
                let done = s
                    .decide_tx(tx, cx, key, &input, expected)
                    .await
                    .map_err(err)?;
                (
                    done.version,
                    json!({"before": {"status": before.status, "decision": decision_label(&before)}}),
                )
            }
            Change::Rules(input) => {
                let before = self.read_flag(s, cx, key).await?;
                let previous = hand_rules(&before, &input.environment);
                let environment = input.environment.clone();
                let (version, _) = s
                    .set_rules_tx(
                        tx,
                        cx,
                        key,
                        &input.environment,
                        SetFlagRules {
                            rules: input.rules,
                            reason: input.reason,
                        },
                        expected,
                    )
                    .await
                    .map_err(err)?;
                (
                    version,
                    json!({"environment": environment, "rules": previous, "before": {"rules": previous}}),
                )
            }
            Change::State(input) => {
                let before = self.read_flag(s, cx, key).await?;
                let environment = input.environment.clone();
                match input.action {
                    StateAction::Kill => {
                        let version = s
                            .kill_tx(
                                tx,
                                cx,
                                key,
                                KillFlag {
                                    environment: input.environment,
                                    value: input.value,
                                    reason: input.reason.unwrap_or_default(),
                                },
                                expected,
                            )
                            .await
                            .map_err(err)?;
                        (
                            version,
                            json!({"action": "kill", "environment": environment, "before": {"killed": false}}),
                        )
                    }
                    StateAction::Restore => {
                        let state = before
                            .environments
                            .iter()
                            .find(|e| e.environment == input.environment);
                        let (value, reason) = state.map_or((None, None), |e| {
                            (e.kill_value.clone(), e.kill_reason.clone())
                        });
                        let version = s
                            .restore_tx(
                                tx,
                                cx,
                                key,
                                RestoreFlag {
                                    environment: input.environment,
                                },
                                expected,
                            )
                            .await
                            .map_err(err)?;
                        (
                            version,
                            json!({"action": "restore", "environment": environment, "kill_value": value, "kill_reason": reason, "before": {"killed": true}}),
                        )
                    }
                }
            }
        };
        Ok(Applied {
            version: Some(version),
            created_ref: None,
            created_id: None,
            at: cx.now(),
            inverse,
        })
    }
}

#[async_trait]
impl ApplyHandler for Handler {
    fn kind(&self) -> &'static str {
        CHANGE_KIND
    }

    fn class(&self) -> ProposalClass {
        ProposalClass::EntityPatch
    }

    async fn validate(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_ab(e, false))?;
        if edits.is_some() {
            return Err(invalid(
                "an A/B tests change cannot be edited by a reviewer",
            ));
        }
        let (payload, change) = payload(view)?;
        let key = target(view, payload.op)?;
        let base = base_version(view)?;
        let (experiment, flag) = if payload.op.is_flag() {
            let flag = self.read_flag(&s, cx, &key).await?;
            if let Change::Rules(r) = &change {
                s.check_environment("/environment", &r.environment)
                    .map_err(|e| from_ab(e, false))?;
            }
            if let Change::State(st) = &change {
                s.check_environment("/environment", &st.environment)
                    .map_err(|e| from_ab(e, false))?;
            }
            (None, Some(flag))
        } else {
            (Some(self.read_experiment(&s, cx, &key).await?), None)
        };
        let version = experiment
            .as_ref()
            .map(|e| e.version)
            .or_else(|| flag.as_ref().map(|f| f.version))
            .ok_or_else(unknown)?;
        if version != base {
            return Err(stale(version));
        }
        if let Some(e) = &experiment {
            let admitted = match payload.op {
                ChangeOp::Extend | ChangeOp::Replan | ChangeOp::Stop => {
                    e.status == ExperimentStatus::Running
                }
                ChangeOp::Decide => {
                    matches!(
                        e.status,
                        ExperimentStatus::Running | ExperimentStatus::Stopped
                    )
                }
                _ => true,
            };
            if !admitted {
                return Err(refused(
                    ErrorCode::Conflict,
                    "the experiment's status does not admit this change",
                ));
            }
        }
        if let Some(f) = &flag
            && f.state == wrapt_ab_api::FlagState::Archived
        {
            return Err(refused(ErrorCode::Conflict, "the flag is archived"));
        }
        Ok(Validated {
            version: Some(version),
            fields: fields_of(&change),
            field_classes: Vec::new(),
            current: current_values(&change, experiment.as_ref(), flag.as_ref()),
            policy_floor: Some(PolicyFloor::Review),
            acl: None,
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_ab(e, false))?;
        if call.edits.is_some() {
            return Err(invalid(
                "an A/B tests change cannot be edited by a reviewer",
            ));
        }
        let view = call.view;
        let (payload, change) = payload(view)?;
        let key = target(view, payload.op)?;
        let base = base_version(view)?;
        self.ledgered(&s, cx, view.id, "apply", call.attempt, async |tx| {
            self.perform(&s, cx, tx, &key, base, change).await
        })
        .await
    }

    async fn revert(&self, cx: &Ctx, call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_ab(e, true))?;
        let view = call.view;
        let (payload, _) = payload(view)?;
        // Only flag changes have an inverse: a stop, a decision and the plan records are history.
        if !payload.op.is_flag() {
            return Err(ApplyError::Unsupported);
        }
        let key = target(view, payload.op)?;
        let applied = call.applied;
        let at = applied
            .version
            .ok_or_else(|| invalid("the applied change has no version"))?;
        self.ledgered(&s, cx, view.id, "revert", call.attempt, async |tx| {
            let current = self.read_flag(&s, cx, &key).await?;
            if current.version != at {
                return Err(ApplyError::Conflict {
                    current: json!({"version": current.version}),
                });
            }
            let environment = applied.inverse["environment"]
                .as_str()
                .ok_or_else(|| invalid("the recorded inverse is invalid"))?
                .to_owned();
            let err = |e| from_ab(e, true);
            let version = match payload.op {
                ChangeOp::FlagRules => {
                    let rules: Vec<NewFlagRule> =
                        serde_json::from_value(applied.inverse["rules"].clone())
                            .map_err(|_| invalid("the recorded inverse is invalid"))?;
                    s.set_rules_tx(
                        tx,
                        cx,
                        &key,
                        &environment,
                        SetFlagRules {
                            rules,
                            reason: Some(format!("Reverts {}", view.key)),
                        },
                        Some(at),
                    )
                    .await
                    .map_err(err)?
                    .0
                }
                _ => match applied.inverse["action"].as_str() {
                    Some("kill") => s
                        .restore_tx(tx, cx, &key, RestoreFlag { environment }, Some(at))
                        .await
                        .map_err(err)?,
                    Some("restore") => s
                        .kill_tx(
                            tx,
                            cx,
                            &key,
                            KillFlag {
                                environment,
                                value: applied
                                    .inverse
                                    .get("kill_value")
                                    .filter(|v| !v.is_null())
                                    .cloned(),
                                reason: applied.inverse["kill_reason"]
                                    .as_str()
                                    .map_or_else(|| format!("Reverts {}", view.key), str::to_owned),
                            },
                            Some(at),
                        )
                        .await
                        .map_err(err)?,
                    _ => return Err(invalid("the recorded inverse is invalid")),
                },
            };
            Ok(Reverted {
                version: Some(version),
                at: cx.now(),
            })
        })
        .await
    }

    async fn settle(
        &self,
        id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        let err = || SettleError("A/B tests settlement unavailable".into());
        let s = self.service().map_err(|_| err())?;
        let cx = Ctx::system("ab.apply", s.deps.clock.clone());
        let mut tx = Tx::begin(&s.deps.db, SCHEMA, &cx)
            .await
            .map_err(|_| err())?;
        if crate::fence::ensure_open(&mut tx).await.is_err() {
            let _ = tx.rollback().await;
            return Err(err());
        }
        let name = match op {
            Operation::Apply => "apply",
            Operation::Revert => "revert",
        };
        let (_, value) = ledger::lock(&mut tx, id.as_uuid(), name)
            .await
            .map_err(|_| err())?;
        if let Some(value) = value {
            return match op {
                Operation::Apply => serde_json::from_value(value).map(Settled::Applied),
                Operation::Revert => serde_json::from_value(value).map(Settled::Reverted),
            }
            .map_err(|_| err());
        }
        ledger::fence(&mut tx, id.as_uuid(), name, attempt(through))
            .await
            .map_err(|_| err())?;
        tx.commit().await.map_err(|_| err())?;
        Ok(Settled::NotApplied)
    }

    async fn render_diff(&self, cx: &Ctx, view: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let s = self.service()?;
        s.enabled(cx).map_err(|e| from_ab(e, false))?;
        let (payload, change) = payload(view)?;
        let key = target(view, payload.op)?;
        let (experiment, flag) = if payload.op.is_flag() {
            (None, Some(self.read_flag(&s, cx, &key).await?))
        } else {
            (Some(self.read_experiment(&s, cx, &key).await?), None)
        };
        let live = current_values(&change, experiment.as_ref(), flag.as_ref());
        // `before` comes from the recorded inverse, then the approval values, then the live row.
        let before = |field: &str| -> Value {
            view.applied
                .as_ref()
                .and_then(|a| a.inverse["before"].get(field))
                .or_else(|| view.validated.as_ref().and_then(|v| v.get(field)))
                .cloned()
                .or_else(|| live.get(field).cloned())
                .unwrap_or(Value::Null)
        };
        let row = |field: &str, label: &str, value_type: DiffValueType, after: Value| DiffRow {
            field: field.to_owned(),
            label: label.to_owned(),
            value_type,
            before: before(field),
            after,
            source: None,
            confidence: None,
            edited: None,
            proposed: None,
        };
        let mut rows = match &change {
            Change::Extend(i) => vec![row(
                "end_at",
                "Planned end",
                DiffValueType::Date,
                json!(i.end_at),
            )],
            Change::Replan(i) => vec![row(
                "planned_units_per_arm",
                "Planned units per arm",
                DiffValueType::Number,
                json!(i.planned_units_per_arm),
            )],
            Change::Stop(i) => vec![row(
                "status",
                "Status",
                DiffValueType::Enum,
                json!(format!("stopped ({})", i.reason)),
            )],
            Change::Decide(i) => vec![
                row("status", "Status", DiffValueType::Enum, json!("decided")),
                row(
                    "decision",
                    "Decision",
                    DiffValueType::Text,
                    json!(match &i.variant_key {
                        Some(v) => format!("{} {v}", i.outcome.as_str()),
                        None => i.outcome.as_str().to_owned(),
                    }),
                ),
            ],
            Change::Rules(i) => vec![row(
                "rules",
                &format!("Rules in {}", i.environment),
                DiffValueType::List,
                serde_json::to_value(&i.rules).unwrap_or(Value::Null),
            )],
            Change::State(i) => vec![row(
                "killed",
                &format!("Kill switch in {}", i.environment),
                DiffValueType::Enum,
                json!(matches!(i.action, StateAction::Kill)),
            )],
        };
        if experiment.is_some() {
            let line = match AbService::results(&s, cx, &key).await {
                Ok(results) => result_line(&results),
                Err(AbError::Unavailable) => return Err(unknown()),
                Err(_) => "Results are not available to you".into(),
            };
            rows.push(DiffRow {
                field: "primary_result".into(),
                label: "Current result".into(),
                value_type: DiffValueType::Text,
                before: json!(line),
                after: json!(line),
                source: None,
                confidence: None,
                edited: None,
                proposed: None,
            });
        }
        Ok(DiffDoc::EntityPatch { rows })
    }
}
