//! D5 source derivation, authorization, validation and serialized submission.
use super::{attempt, decide, destination, guards, read, repo};
use crate::{ShellDeps, inbox::internal};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;
use uuid::Uuid;
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PolicyMode, Scope, ScopeLevel};
use wrapt_db::Tx;
use wrapt_graph::{Acl, NewEntity, ResolveState};
use wrapt_shell_api::*;

async fn replay(
    tx: &mut Tx,
    cx: &Ctx,
    source: &str,
    draft: &ProposalDraft,
    submitted: &Value,
) -> Result<Option<repo::Row>, ShellError> {
    let Some(row) = repo::idempotent(tx, cx, source, &draft.idempotency_key).await? else {
        return Ok(None);
    };
    // Visibility precedes the comparison: an inaccessible existing proposal reveals nothing.
    let visible = read::row(tx, cx.principal(), &row.key()?.to_string(), false).await?;
    if &visible.submitted != submitted {
        return Err(ShellError::IdempotencyKeyReused);
    }
    Ok(Some(visible))
}
fn size_and_limits(d: &ProposalDraft) -> Result<(), ShellError> {
    if serde_json::to_vec(
        &json!({"payload":d.payload,"rationale_md":d.rationale_md,"sources":d.sources}),
    )
    .map_err(internal)?
    .len()
        > 65_536
    {
        return Err(ShellError::TooLarge);
    }
    if d.confidence
        .is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v))
    {
        return Err(ShellError::Invalid(
            "confidence must be between 0 and 1".into(),
        ));
    }
    if d.sources.len() > 20 || d.reviewers.len() > 10 {
        return Err(ShellError::Invalid(
            "at most 20 sources and 10 reviewers are allowed".into(),
        ));
    }
    if d.idempotency_key.is_empty() {
        return Err(ShellError::Invalid("idempotency_key is required".into()));
    }
    Ok(())
}
type Principals = std::collections::HashMap<UserId, Option<wrapt_core::principal::Principal>>;
/// The reviewer when the draft names none: the accountable user, except for a plugin's token,
/// which acts as the system user (no reviewer): the admin who installed the plugin reviews its
/// proposals, and the proposal still names the plugin as its proposer.
async fn default_reviewer(deps: &ShellDeps, cx: &Ctx) -> Result<UserId, ShellError> {
    if let Some(plugin) = &cx.principal().plugin_id {
        match deps
            .identity
            .plugin_accounts()
            .installing_admin(plugin)
            .await
        {
            Ok(Some(admin)) => return Ok(UserId::from_uuid(admin)),
            Ok(None) => {}
            Err(e) => {
                tracing::error!(error=%e,"plugin reviewer lookup failed");
                return Err(ShellError::Unavailable("identity".into()));
            }
        }
    }
    Ok(cx.actor().user_id())
}

async fn reviewers(
    deps: &ShellDeps,
    cx: &Ctx,
    d: &ProposalDraft,
) -> Result<(Vec<UserId>, Principals), ShellError> {
    let mut users = if d.reviewers.is_empty() {
        vec![default_reviewer(deps, cx).await?]
    } else {
        d.reviewers.clone()
    };
    users.sort();
    users.dedup();
    // An active, non-system person has a principal; one identity call checks every reviewer
    // and the principals are kept for the review request.
    let principals = deps
        .identity
        .principals_for(&users, wrapt_core::principal::PrincipalKind::Session)
        .await
        .map_err(|e| {
            tracing::error!(error=%e,"reviewer lookup failed");
            ShellError::Unavailable("identity".into())
        })?;
    if users
        .iter()
        .any(|id| principals.get(id).is_none_or(Option::is_none))
    {
        return Err(ShellError::Invalid(
            "reviewers must be active people".into(),
        ));
    }
    Ok((users, principals))
}
/// Replace every module diff shape's claimed before with the validator's authoritative values.
fn authoritative(mut payload: Value, validated: &Validated, class: ProposalClass) -> Value {
    if let Some(changes) = payload.get_mut("changes").and_then(Value::as_array_mut) {
        for change in changes {
            if let Some(field) = change
                .get("field")
                .and_then(Value::as_str)
                .map(str::to_owned)
            {
                change["before"] = validated
                    .current
                    .get(&field)
                    .cloned()
                    .unwrap_or(Value::Null);
            }
        }
    }
    if let Some(fields) = payload.get_mut("fields").and_then(Value::as_object_mut) {
        for (field, change) in fields {
            if change.get("after").is_some() {
                change["before"] = validated.current.get(field).cloned().unwrap_or(Value::Null);
            }
        }
    }
    if class == ProposalClass::LongText {
        let field = payload["field"].as_str().unwrap_or("body");
        let before = validated.current.get(field).cloned().unwrap_or(Value::Null);
        payload["before_md"] = before;
    }
    payload
}

enum Outcome {
    Submitted { row: Box<repo::Row>, replayed: bool },
    Denied,
}

pub(crate) async fn submit(
    deps: &ShellDeps,
    cx: &Ctx,
    draft: ProposalDraft,
) -> Result<Submitted, ShellError> {
    match perform(deps, cx, draft).await? {
        Outcome::Submitted { row, replayed } => Ok(Submitted {
            proposal: read::present(deps, cx, &row, false).await?,
            replayed,
        }),
        Outcome::Denied => Err(ShellError::Forbidden),
    }
}

pub(crate) async fn gate(
    deps: &ShellDeps,
    cx: &Ctx,
    draft: ProposalDraft,
) -> Result<GateOutcome, ShellError> {
    match perform(deps, cx, draft).await? {
        Outcome::Submitted { row, .. } => {
            let key = row.key()?;
            if row.test {
                Ok(GateOutcome::Recorded(key))
            } else if matches!(row.state.as_str(), "applied" | "auto_applied") {
                Ok(GateOutcome::Applied {
                    key,
                    applied: row
                        .view()?
                        .applied
                        .ok_or_else(|| internal("applied result missing"))?,
                })
            } else if row.decided_by.as_deref() == Some("policy") && row.op.is_some() {
                Ok(GateOutcome::Pending(key))
            } else {
                Ok(GateOutcome::Proposed(key))
            }
        }
        Outcome::Denied => Ok(GateOutcome::Denied),
    }
}

/// Whether a proposal kind of `kind_module` may target an entity whose graph row says
/// `entity_module`: the same module, or the two members of the owner group of the entity's prefix
/// (ADR-0126 section 15, release R2: people and organizations belong to the Directory, and the
/// CRM's kinds still act on them, so an entity of either owner takes the other's kinds).
fn same_module(
    graph: &wrapt_graph::Graph,
    key: &wrapt_core::refs::Ref,
    entity_module: &str,
    kind_module: &str,
) -> bool {
    entity_module == kind_module
        || match key {
            wrapt_core::refs::Ref::Key(k) => graph.registry().prefix(&k.key.prefix()),
            wrapt_core::refs::Ref::External(_) => None,
        }
        .is_some_and(|spec| spec.in_owner_group(entity_module) && spec.in_owner_group(kind_module))
}

async fn perform(deps: &ShellDeps, cx: &Ctx, draft: ProposalDraft) -> Result<Outcome, ShellError> {
    super::require_write(cx.principal())?;
    let source = super::source(cx, draft.source_ref.as_deref())?;
    let submitted = serde_json::to_value(&draft).map_err(internal)?;
    let handler = deps
        .registry
        .apply_handler(&draft.kind)
        .ok_or_else(|| ShellError::Invalid("unregistered proposal kind".into()))?;
    let module = draft
        .kind
        .split_once('.')
        .ok_or_else(|| internal("invalid registered kind"))?
        .0;
    let class = handler.class();
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let mut target_project = None;
    let (target, acl) = if let Some(reference) = &draft.target_ref {
        if class == ProposalClass::EntityCreate {
            return Err(ShellError::Invalid("entity_create has no target".into()));
        }
        let resolved = deps
            .graph
            .resolve_one(&mut tx, cx.principal(), reference)
            .await
            .map_err(internal)?;
        let (ResolveState::Active | ResolveState::Archived, Some(id)) =
            (resolved.state, resolved.id)
        else {
            return Err(ShellError::NotFound);
        };
        let acl = deps
            .graph
            .entity_acl(&mut tx, cx.principal(), &[id])
            .await
            .map_err(internal)?
            .remove(&id)
            .ok_or(ShellError::NotFound)?;
        let key = resolved
            .canonical_ref
            .as_ref()
            .unwrap_or(&resolved.reference);
        if !same_module(&deps.graph, key, &acl.module, module) {
            return Err(ShellError::Invalid(
                "kind and target must belong to the same module".into(),
            ));
        }
        super::require_target_write(cx.principal(), id, module, &acl.acl)?;
        // A null project reads as the first project until the contract step.
        target_project = Some(
            deps.graph
                .projects_of(&mut tx, &[id])
                .await
                .map_err(internal)?
                .get(&id)
                .copied()
                .flatten()
                .unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID),
        );
        (
            Some(Target {
                id,
                reference: resolved.canonical_ref.unwrap_or(resolved.reference),
            }),
            acl.acl,
        )
    } else {
        if class != ProposalClass::EntityCreate {
            return Err(ShellError::Invalid(
                "this proposal class requires a target".into(),
            ));
        }
        let acl = draft.acl.as_ref().map_or_else(Acl::org, |a| Acl {
            visibility: a.visibility,
            principals: a.acl_principals.clone(),
            data_class: a.data_class,
        });
        if let Err(error) = super::require_target_write(cx.principal(), Uuid::nil(), module, &acl) {
            // A limited module hides creation; a person lacking create permission is forbidden.
            if cx
                .principal()
                .agent
                .as_ref()
                .and_then(|a| a.resource_limit.as_ref())
                .is_some_and(|l| l.limits(module))
            {
                return Err(ShellError::NotFound);
            }
            return Err(match error {
                ShellError::NotFound => ShellError::Forbidden,
                e => e,
            });
        }
        (None, acl)
    };
    if let Some(row) = replay(&mut tx, cx, &source, &draft, &submitted).await? {
        tx.rollback().await.map_err(internal)?;
        return Ok(Outcome::Submitted {
            row: Box::new(row),
            replayed: true,
        });
    }
    tx.rollback().await.map_err(internal)?;
    size_and_limits(&draft)?;
    let id = Uuid::now_v7();
    let view = ProposalView {
        id: ProposalId::from_uuid(id),
        key: "PC-1".parse().map_err(internal)?,
        kind: draft.kind.clone(),
        class,
        state: ProposalState::Pending,
        target: target.clone(),
        base_version: None,
        payload: draft.payload.clone(),
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
    };
    let validated = handler
        .validate(cx, &view, None)
        .await
        .map_err(super::apply_error)?;
    let acl = if class == ProposalClass::EntityCreate {
        if let Some(authoritative) = &validated.acl {
            let acl = Acl {
                visibility: authoritative.visibility,
                principals: authoritative.acl_principals.clone(),
                data_class: authoritative.data_class,
            };
            super::require_target_write(cx.principal(), Uuid::nil(), module, &acl)?;
            acl
        } else {
            acl
        }
    } else {
        acl
    };
    let declared = if class == ProposalClass::EntityCreate {
        handler
            .destination_project(cx, &view)
            .await
            .map_err(super::apply_error)?
    } else {
        None
    };
    let project = destination::resolve(
        deps,
        cx,
        &destination::Inputs {
            module,
            named: draft.project.as_deref(),
            target: target_project,
            declared,
        },
    )
    .await?;
    let (reviewers, reviewer_principals) = reviewers(deps, cx, &draft).await?;
    let mut guard_config = json!({});
    let mut evaluation = if super::is_agent(cx) {
        let scope = Scope::Module {
            module: module.parse().map_err(internal)?,
            level: ScopeLevel::Write,
        };
        let mode = match agent_write_policy(cx.principal(), scope) {
            WriteDecision::Deny => PolicyMode::Deny,
            WriteDecision::Apply => PolicyMode::Direct,
            WriteDecision::Gate(mode) => mode,
        };
        guard_config = if let Some(agent) = &cx.principal().agent {
            match deps
                .identity
                .agent_grants()
                .get(
                    &Ctx::system("review.policy", deps.clock.clone()),
                    agent.grant_id,
                )
                .await
            {
                Ok(grant) => grant
                    .policies
                    .get(scope.to_string())
                    .or_else(|| grant.policies.get("*"))
                    .and_then(|p| p.get("guards"))
                    .cloned()
                    .unwrap_or_else(|| json!({})),
                Err(wrapt_identity::IdentityError::NotFound) => Value::Null,
                Err(e) => {
                    tracing::error!(error=%e,"review policy lookup failed");
                    return Err(ShellError::Unavailable("identity".into()));
                }
            }
        } else {
            Value::Null
        };
        let mut refs = BTreeSet::new();
        let mut sources = draft.sources.clone();
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
            .await
            .map_err(internal)?;
        for citation in &mut sources {
            if citation.url.is_some() {
                continue;
            }
            if let Some(reference) = &citation.reference {
                let resolved = deps
                    .graph
                    .resolve_one(&mut tx, cx.principal(), reference)
                    .await
                    .map_err(internal)?;
                if matches!(
                    resolved.state,
                    ResolveState::Active | ResolveState::Archived | ResolveState::Merged
                ) {
                    let canonical = resolved.canonical_ref.unwrap_or(resolved.reference);
                    refs.insert(canonical.clone());
                    citation.reference = Some(canonical);
                }
            }
        }
        tx.rollback().await.map_err(internal)?;
        let evaluation = guards::evaluate(&guards::GuardInput {
            class,
            mode,
            guards: &guard_config,
            confidence: draft.confidence,
            fields: &validated.fields,
            current: &validated.current,
            sources: &sources,
            resolvable_refs: &refs,
            // The intent transaction reserves the budget after definitive idempotency lookup.
            remaining_budget: 1,
            test: draft.test,
            floor: validated.policy_floor,
            review_required: draft.review_required,
        });
        Some(evaluation)
    } else if draft.test {
        Some(guards::evaluate(&guards::GuardInput {
            class,
            mode: PolicyMode::Review,
            guards: &guard_config,
            confidence: draft.confidence,
            fields: &validated.fields,
            current: &validated.current,
            sources: &draft.sources,
            resolvable_refs: &BTreeSet::new(),
            remaining_budget: 1,
            test: true,
            floor: validated.policy_floor,
            review_required: draft.review_required,
        }))
    } else {
        None
    };
    if evaluation
        .as_ref()
        .is_some_and(|e| e.outcome == guards::Outcome::Denied)
    {
        return Ok(Outcome::Denied);
    }
    let payload = authoritative(draft.payload.clone(), &validated, class);
    let expires = wrapt_core::time::Timestamp::from_jiff(
        cx.now()
            .as_jiff()
            .checked_add(
                if evaluation
                    .as_ref()
                    .is_some_and(|e| e.outcome == guards::Outcome::Recorded)
                {
                    Duration::from_secs(7 * 86_400)
                } else {
                    handler
                        .expires_after()
                        .unwrap_or(Duration::from_secs(14 * 86_400))
                },
            )
            .map_err(internal)?,
    );
    let mut tx = Tx::begin(&deps.db, crate::SCHEMA, cx)
        .await
        .map_err(internal)?;
    let idem = format!(
        "review:idem:{}:{}:{}",
        cx.actor().user_id(),
        source,
        draft.idempotency_key
    );
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
        .bind(idem)
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    if let Some(target) = &target {
        let key = format!(
            "review:sup:{}:{}:{}",
            source,
            cx.actor().user_id(),
            target.id
        );
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1,0))")
            .bind(key)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
    }
    if let Some(row) = replay(&mut tx, cx, &source, &draft, &submitted).await? {
        tx.rollback().await.map_err(internal)?;
        return Ok(Outcome::Submitted {
            row: Box::new(row),
            replayed: true,
        });
    }
    if let Some(evaluation) = &mut evaluation
        && evaluation.outcome == guards::Outcome::ApplyDirect
        && let Some(max) = guard_config
            .get("max_items_per_run")
            .and_then(Value::as_u64)
    {
        let count = if let Ok(max) = i64::try_from(max)
            && max > 0
        {
            sqlx::query_scalar::<_, i64>(
                "INSERT INTO shell.run_counter (source_ref,kind,count) VALUES ($1,$2,1) \
                 ON CONFLICT (source_ref,kind) DO UPDATE SET count=run_counter.count+1 \
                 WHERE run_counter.count < $3 RETURNING count",
            )
            .bind(&source)
            .bind(&draft.kind)
            .bind(max)
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?
        } else {
            None
        };
        if count.is_none() {
            evaluation.outcome = guards::Outcome::Proposed;
            evaluation.policy_outcome["outcome"] = json!("proposed");
            if let Some(results) = evaluation.policy_outcome["guards"].as_array_mut() {
                for result in results {
                    if result["name"] == "max_items_per_run" {
                        result["passed"] = json!(false);
                    }
                }
            }
        }
    }
    let outcome = evaluation
        .as_ref()
        .map_or(guards::Outcome::Proposed, |e| e.outcome);
    let older: Vec<repo::Row> = if let Some(target) = &target
        && outcome == guards::Outcome::Proposed
    {
        sqlx::query_as(
            "SELECT * FROM shell.proposal WHERE source_ref=$1 AND created_by=$2 \
             AND target_id=$3 AND kind=$4 AND fields && $5 AND state='pending' \
             AND decided_by IS NULL AND op IS NULL AND NOT test ORDER BY id FOR UPDATE",
        )
        .bind(&source)
        .bind(cx.actor().user_id().as_uuid())
        .bind(target.id)
        .bind(&draft.kind)
        .bind(&validated.fields)
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?
    } else {
        Vec::new()
    };
    for old in &older {
        repo::transition(
            deps,
            &mut tx,
            cx,
            old.id,
            ProposalState::Pending,
            ProposalState::Withdrawn,
            None,
        )
        .await?;
        super::inbox::resolve(deps, &mut tx, old).await?;
    }
    // The PC entity is registered first: the graph allocates the key, and the proposal row is
    // inserted with that number. Both happen in this transaction, so their order is invisible
    // outside it, and concurrent submits never wait on each other for a key.
    let key = deps
        .graph
        .register_entity_in_project(
            &mut tx,
            NewEntity {
                id,
                prefix: wrapt_core::refs::Prefix::new("PC"),
                title: "Proposed change".into(),
                chip_state: Some("pending".into()),
                acl: acl.clone(),
            },
            Some(project),
        )
        .await
        .map_err(internal)?;
    let source_id = if let Ok(reference) = source.parse() {
        let resolved = deps
            .graph
            .resolve_one(&mut tx, cx.principal(), &reference)
            .await
            .map_err(internal)?;
        if matches!(
            resolved.state,
            ResolveState::Active | ResolveState::Archived
        ) {
            resolved.id
        } else {
            None
        }
    } else {
        None
    };
    let mut row = repo::insert(
        &mut tx,
        cx,
        &repo::New {
            id,
            number: i64::try_from(key.number()).map_err(internal)?,
            class,
            draft: &draft,
            submitted: &submitted,
            source: &source,
            source_id,
            module,
            target: target.as_ref(),
            acl: &acl,
            validated: &validated,
            payload: &payload,
            reviewers: &reviewers,
            expires,
            policy_outcome: evaluation.as_ref().map(|e| &e.policy_outcome),
            guards: evaluation.as_ref().map(|_| &guard_config),
            test: outcome == guards::Outcome::Recorded,
            project,
        },
    )
    .await?;
    if outcome == guards::Outcome::ApplyDirect {
        sqlx::query("UPDATE shell.proposal SET decided_by='policy' WHERE id=$1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(internal)?;
        decide::set_op(&mut tx, cx, id, "apply").await?;
        row = attempt::begin(&mut tx, cx, id).await?;
    }
    for old in &older {
        sqlx::query(
            "UPDATE shell.proposal_transition SET note=$2 WHERE proposal_id=$1 \
             AND seq=(SELECT max(seq) FROM shell.proposal_transition WHERE proposal_id=$1)",
        )
        .bind(old.id)
        .bind(format!("superseded by {key}"))
        .execute(&mut *tx)
        .await
        .map_err(internal)?;
    }
    repo::submitted(deps, &mut tx, &row).await?;
    super::inbox::raise_request(deps, &mut tx, cx, &row, Some(reviewer_principals)).await?;
    tx.commit().await.map_err(internal)?;
    if outcome == guards::Outcome::ApplyDirect {
        row = Box::pin(attempt::run(deps, cx, &row)).await?;
    }
    Ok(Outcome::Submitted {
        row: Box::new(row),
        replayed: false,
    })
}
