//! The agent grant of a thread (plan D8, ADR-0009).
//!
//! A thread's agent reaches company data only through a grant that identity issues for the
//! sandbox `th-<n>`: scopes and toolsets of **every installed module** and the data classes its
//! owner holds ([`access_for`]; threads-ux-v2 D4), the grant expires after 12 hours and is limited
//! to its own thread. The thread's classification is raised, in its own transaction, before the
//! grant is issued, so it is never behind the grant, and renewal raises it before it amends the
//! grant.
//!
//! # The recoverable protocol
//!
//! The threads role has no `identity.*` privileges and identity issues in an identity
//! transaction, so a grant cannot be made atomically with the thread row. It is made recoverable
//! instead:
//!
//! 1. **intent** ([`record_intent`]): `sandbox.grant_state = issuing` and `grant_intent_at`,
//!    written in the thread transaction that admits, resumes or hands over the thread. An open
//!    intent is reused by a retry;
//! 2. **issue** ([`issue`]): an identity transaction issues the grant. When the sandbox already
//!    has a live grant that matches (same owner, same subject, created at or after the intent)
//!    it is **adopted** instead; a live grant that does not match is revoked first;
//! 3. **record** ([`record`]): a thread transaction stores the grant id and `grant_state = live`
//!    **only if** the sandbox still has the intent's generation, the thread still holds a
//!    grant-bearing status and the intent is open; otherwise the fresh grant is **revoked at
//!    once** ([`Recorded::Revoked`]).
//!
//! `apply` runs the three steps inline in the caller's transaction (the common case); the
//! steps are public so a crash between any two of them can be reproduced in tests. Whatever
//! happens in between, the invariants hold:
//!
//! * stop, suspend, finish, failure and handover revoke the sandbox's **latest** grant
//!   (`latest_for_sandbox`) when it is live, whatever id is recorded;
//! * [`reconcile`] (job `threads.grants.reconcile`, every minute) revokes a live grant whose
//!   thread may not hold one, whose owner or subject does not match, or that was created before
//!   the current intent, adopts a matching live grant that was never recorded and finishes an
//!   intent that never got its grant. It leaves intents younger than 30 seconds alone.
//!
//! Guests get no grant (identity refuses it): their thread runs without MCP and company data.
//!
//! # Loop-run threads (AG6d plan D5)
//!
//! The thread of a loop run (`kind = loop_run`) takes the same protocol with a different grant:
//! subject `L-n/run-m` (so identity derives `AgentKind::LoopRun`), exactly the run's scopes,
//! data classes, toolsets, policies and tools as Loops decided them, no resource limit, and an
//! expiry of the run's deadline plus ten minutes. Renewal, rotation and source or context changes
//! never touch it. [`thread_for_subject`] is the one mapping from a grant subject (`TH-n` or
//! `L-n/run-m`) back to its thread.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{
    Ctx, Timestamp,
    id::{GrantId, UserId},
    principal::{DataClass, LimitedEntity, PrincipalKind, ResourceLimit, Role, Scope},
    refs::Ref,
};
use wrapt_db::{RetryPolicy, Tx, retry_tx};
use wrapt_identity::{
    AgentAmendment, AgentGrant, Binding, IdentityError, NewAgentGrant, SCHEMA as IDENTITY,
};
use wrapt_threads_api::{DataSource, ThreadId, ThreadKind, ThreadStatus, ThreadsError};

use crate::repo::{self, ThreadRow, Which};
use crate::service::{Failure, Service, unavailable};
use crate::{SCHEMA, ThreadsDeps};

/// How long a grant lives, and how far renewal extends it.
const TTL_SECS: i64 = 12 * 3600;
/// Identity's longest life of a grant.
const MAX_LIFE_SECS: i64 = 7 * 24 * 3600;
/// Renew when less than this is left.
const RENEW_BELOW_SECS: i64 = 6 * 3600;
/// Reconcile leaves an intent alone this long (the protocol may be in flight).
const GRACE_SECS: i64 = 30;
/// Sandboxes reconcile looks at per run.
const BATCH: i64 = 500;

/// What happened to the thread that the grant must follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantChange {
    /// The thread was admitted or resumed: issue a grant for the owner.
    Issue,
    /// The thread stopped, suspended, finished, failed or was handed over: revoke the live
    /// grant of its sandbox, whatever id is recorded. The text is the cause (`suspended`,
    /// `stopped`, `finished`, `handover`, ...); identity stores `thread_<cause>`.
    Revoke(&'static str),
}

/// A company module Threads gives its agents: the module's data source.
pub type CompanyModule = DataSource;

/// The access a grant carries (plan D4). All lists are sorted and free of duplicates, so a
/// snapshot of them is stable.
#[derive(Debug, Clone, PartialEq)]
pub struct GrantAccess {
    /// Module scopes (`tasks:write`).
    pub scopes: Vec<String>,
    /// Toolset ids (`tasks-write`).
    pub toolsets: Vec<String>,
    /// Restricted data classes (`revenue`), never `secrets`.
    pub data_classes: Vec<String>,
    /// ADR-0009's write policies.
    pub policies: Value,
}

const ALWAYS_SCOPES: &[&str] = &[
    "threads:read",
    "threads:write",
    "search:read",
    "links:read",
    "internet:read",
    "comments:write",
    "review:write",
    "inbox:write",
];
/// The shell-hosted toolsets `comments`, `inbox` and `review` (MCP2) hold read and write tools
/// in one toolset (ADR-0012); the always-on `*:write` scopes above imply their `*:read`.
const ALWAYS_TOOLSETS: &[&str] = &[
    "comments",
    "core",
    "inbox",
    "internet",
    "review",
    "threads",
    "threads-write",
];

/// A module's scopes and toolsets, in every grant while the module is installed.
const fn module_access(
    module: CompanyModule,
) -> (&'static [&'static str], &'static [&'static str]) {
    match module {
        DataSource::Tasks => (&["tasks:read", "tasks:write"], &["tasks", "tasks-write"]),
        DataSource::Notes => (&["notes:read", "notes:write"], &["notes", "notes-write"]),
        DataSource::Boards => (
            &["boards:read", "boards:write"],
            &["boards", "boards-write"],
        ),
        // `product:read` is the catalog access a goal needs: Campaigns validates a goal's metric
        // through the analytics catalog as the caller (plan amendment A3); it opens no Product tool.
        DataSource::Campaigns => (
            &["campaigns:read", "campaigns:write", "product:read"],
            &["campaigns", "campaigns-partners", "campaigns-write"],
        ),
        // Drafting mail: `outreach.draft` files a proposal a person approves; no tool of either
        // toolset sends (ADR-0110 §4).
        DataSource::Outreach => (
            &["outreach:read", "outreach:write"],
            &["outreach", "outreach-write"],
        ),
        DataSource::Meetings => (&["meetings:read"], &["meetings"]),
        DataSource::Crm => (&["crm:read", "crm:write"], &["crm", "crm-write"]),
        DataSource::Ab => (&["ab:read", "ab:write"], &["ab", "ab-write"]),
        DataSource::Web => (&["web:read", "web:write"], &["web", "web-write"]),
        DataSource::Product => (
            &["product:read", "product:write"],
            &["product", "product-sql", "product-write"],
        ),
        DataSource::Revenue => (&["revenue:read"], &["revenue"]),
    }
}

/// The scopes and toolsets of every installed module in `modules` and the restricted `classes`
/// the owner holds (`secrets` is never granted to an agent), with the write policies.
#[must_use]
pub fn access_for(modules: &[CompanyModule], classes: &[DataClass]) -> GrantAccess {
    let mut scopes: BTreeSet<String> = ALWAYS_SCOPES.iter().map(|s| (*s).to_owned()).collect();
    let mut toolsets: BTreeSet<String> = ALWAYS_TOOLSETS.iter().map(|s| (*s).to_owned()).collect();
    for module in modules {
        let (s, t) = module_access(*module);
        scopes.extend(s.iter().map(|x| (*x).to_owned()));
        toolsets.extend(t.iter().map(|x| (*x).to_owned()));
    }
    let data_classes: BTreeSet<String> = classes
        .iter()
        .filter(|c| **c != DataClass::Secrets)
        .map(|c| c.as_str().to_owned())
        .collect();
    GrantAccess {
        scopes: scopes.into_iter().collect(),
        toolsets: toolsets.into_iter().collect(),
        data_classes: data_classes.into_iter().collect(),
        policies: json!({
            "tasks:write": {"mode": "direct"},
            "notes:write": {"mode": "direct"},
            "boards:write": {"mode": "direct"},
            "campaigns:write": {"mode": "direct"},
            // Never direct: a thread's draft is held for the person's approval.
            "outreach:write": {"mode": "review"},
            "threads:write": {"mode": "direct"},
            "comments:write": {"mode": "direct"},
            "*": {"mode": "review"}
        }),
    }
}

/// An open intent to issue a grant (step 1 of the protocol).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    /// The thread.
    pub thread: ThreadId,
    /// The thread key, `TH-12`.
    pub key: String,
    /// The sandbox id, `th-12`.
    pub sandbox: String,
    /// The sandbox generation the intent was made for.
    pub generation: i64,
    /// When the intent was recorded.
    pub at: Timestamp,
}

/// The result of step 3.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    /// The grant id is stored; the sandbox's grant is live.
    Live,
    /// The thread moved on (new generation, no grant-bearing status, intent closed): the fresh
    /// grant was revoked at once.
    Revoked,
}

/// What a reconcile run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReconcileSummary {
    /// Matching live grants that had not been recorded and now are.
    pub adopted: usize,
    /// Grants revoked as stale.
    pub revoked: usize,
    /// Grants issued to finish an intent.
    pub issued: usize,
}

/// What a renewal run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RenewSummary {
    /// Grants whose expiry was extended.
    pub renewed: usize,
    /// Grants at the seven-day limit that were revoked and issued again.
    pub rotated: usize,
    /// Grants amended to carry classes their owner gained.
    pub reclassified: usize,
}

fn system(deps: &ThreadsDeps) -> Ctx {
    Ctx::system("threads.grants", deps.clock.clone())
}

fn plus(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

/// Whether a thread in `status` may hold a live grant.
const fn bearing(status: ThreadStatus) -> bool {
    matches!(
        status,
        ThreadStatus::Provisioning
            | ThreadStatus::Resuming
            | ThreadStatus::Idle
            | ThreadStatus::Running
    )
}

fn is_live(grant: &AgentGrant, now: Timestamp) -> bool {
    grant.revoked_at.is_none() && grant.expires_at > now
}

fn identity_error(error: &IdentityError) -> ThreadsError {
    match error {
        IdentityError::Conflict("agents are frozen") => ThreadsError::AgentsFrozen,
        other => unavailable(other),
    }
}

fn subject(number: i64) -> Result<Ref, ThreadsError> {
    format!("TH-{number}").parse().map_err(unavailable)
}

/// What a grant subject names: a thread (`TH-12`) or a loop run (`L-3/run-42`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SubjectRef {
    /// `TH-12`, by number.
    Thread(i64),
    /// `L-3/run-42`, by the thread's `loop_run_ref`.
    Run(String),
}

/// Reads a grant subject; anything that is neither a thread key nor a run reference is not ours.
pub(crate) fn parse_subject(subject: &str) -> Option<SubjectRef> {
    if let Some(number) = crate::egress::thread_number(subject) {
        return Some(SubjectRef::Thread(number));
    }
    let (loop_key, run) = subject.split_once("/run-")?;
    let digits = |s: &str| !s.is_empty() && s.len() <= 18 && s.bytes().all(|b| b.is_ascii_digit());
    (loop_key.strip_prefix("L-").is_some_and(digits) && digits(run))
        .then(|| SubjectRef::Run(subject.to_owned()))
}

/// The thread a grant subject belongs to: `(id, number)`. `TH-n` maps by number and `L-n/run-m`
/// by the loop-run reference. Every place that turns a subject back into a thread uses this.
pub(crate) async fn thread_for_subject(
    tx: &mut Tx,
    subject: &str,
) -> Result<Option<(Uuid, i64)>, sqlx::Error> {
    let Some(parsed) = parse_subject(subject) else {
        return Ok(None);
    };
    let row =
        match parsed {
            SubjectRef::Thread(number) => sqlx::query(
                "SELECT id, number FROM threads.thread WHERE number = $1 AND deleted_at IS NULL",
            )
            .bind(number)
            .fetch_optional(&mut **tx)
            .await?,
            SubjectRef::Run(run) => {
                sqlx::query(
                    "SELECT id, number FROM threads.thread
                 WHERE loop_run_ref = $1 AND kind = 'loop_run' AND deleted_at IS NULL",
                )
                .bind(run)
                .fetch_optional(&mut **tx)
                .await?
            }
        };
    row.map(|r| Ok((r.try_get("id")?, r.try_get("number")?)))
        .transpose()
}

/// The grant subject of a thread: its key, or the run reference of a loop-run thread.
pub(crate) fn subject_of(row: &ThreadRow) -> String {
    match (&row.kind, &row.loop_run_ref) {
        (ThreadKind::LoopRun, Some(run)) => run.clone(),
        _ => format!("TH-{}", row.number),
    }
}

fn sandbox_of(number: i64) -> Result<String, ThreadsError> {
    Ok(wrapt_threads_api::sandbox_id(
        u64::try_from(number).map_err(unavailable)?,
    ))
}

/// The cause identity stores: `thread_suspended`, `thread_finished`, `handover`, ...
fn revoke_reason(cause: &str) -> String {
    if cause.starts_with("thread_") || cause == "handover" {
        cause.to_owned()
    } else {
        format!("thread_{cause}")
    }
}

fn classes_of(access: &GrantAccess) -> Vec<DataClass> {
    access
        .data_classes
        .iter()
        .filter_map(|c| DataClass::ALL.iter().find(|k| k.as_str() == c).copied())
        .collect()
}

fn scopes_of(access: &GrantAccess) -> Result<Vec<Scope>, ThreadsError> {
    access
        .scopes
        .iter()
        .map(|s| s.parse::<Scope>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)
}

/// What the issue step needs to know about a thread.
struct Basis {
    thread_id: Uuid,
    number: i64,
    owner: Uuid,
    /// The classes the thread carries (raised before the grant is issued).
    classes: Vec<DataClass>,
    /// The run's access, for a loop-run thread (AG6d plan D5).
    run: Option<RunAccess>,
    /// The subject of the grant: `TH-n`, or the run reference.
    subject: String,
    /// The platform project the grant is bound to (ADR-0112): the thread's own, so the agent
    /// reads that project's data and no other. `None` only for a thread not yet backfilled.
    project: Option<Uuid>,
}

/// What a loop run's grant carries, as the host stored it in `thread.loop_run`.
struct RunAccess {
    scopes: Vec<Scope>,
    data_classes: Vec<DataClass>,
    toolsets: Vec<String>,
    policies: Value,
    tools: Vec<String>,
    /// The deadline plus ten minutes.
    expires_at: Timestamp,
}

/// The grant outlives the run's deadline by this long (ADR-0056 "lifetime = timeout + 10 min").
pub(crate) const RUN_GRACE_SECS: i64 = 600;

fn run_access(run: &Value) -> Result<RunAccess, ThreadsError> {
    let strings = |key: &str| -> Vec<String> {
        run.get(key)
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let scopes = strings("scopes")
        .iter()
        .map(|s| s.parse::<Scope>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(unavailable)?;
    let data_classes = strings("data_classes")
        .iter()
        .filter_map(|c| DataClass::ALL.iter().find(|k| k.as_str() == c).copied())
        .collect();
    let deadline: Timestamp = run
        .get("deadline_at")
        .cloned()
        .and_then(|v| serde_json::from_value(v).ok())
        .ok_or(ThreadsError::Unavailable)?;
    Ok(RunAccess {
        scopes,
        data_classes,
        toolsets: strings("toolsets"),
        policies: run.get("policies").cloned().unwrap_or_else(|| json!({})),
        tools: strings("tools"),
        expires_at: plus(deadline, RUN_GRACE_SECS),
    })
}

async fn basis(tx: &mut Tx, row: &ThreadRow) -> Result<Basis, Failure> {
    let run = if row.kind == ThreadKind::LoopRun {
        let stored: Option<Value> =
            sqlx::query_scalar("SELECT loop_run FROM threads.thread WHERE id = $1")
                .bind(row.id)
                .fetch_one(&mut **tx)
                .await?;
        stored.as_ref().map(run_access).transpose()?
    } else {
        None
    };
    Ok(Basis {
        thread_id: row.id,
        number: row.number,
        owner: row.owner_id,
        // An OpenCode agent never gets a restricted class: its API-key accounts are `external`
        // non-seat endpoints (ADR-0118 decision 5, D11). The thread itself is
        // still classified as its owner (the ACL), only the agent's access stays without it.
        classes: if row.agent == wrapt_threads_api::ThreadAgent::Opencode {
            Vec::new()
        } else {
            row.class_set()?
        },
        run,
        subject: subject_of(row),
        project: row.platform_project_id,
    })
}

async fn owner_is_guest(deps: &ThreadsDeps, owner: Uuid) -> Result<bool, ThreadsError> {
    let user = deps
        .identity
        .user(UserId::from_uuid(owner))
        .await
        .map_err(|e| identity_error(&e))?;
    Ok(user.is_some_and(|u| u.role == Role::Guest))
}

/// The restricted classes `owner` holds now, without `secrets`: the owner's session
/// principal in identity (plan D4). A person identity does not know holds none.
async fn owner_classes(deps: &ThreadsDeps, owner: Uuid) -> Result<Vec<DataClass>, ThreadsError> {
    let principal = deps
        .identity
        .principal_for(UserId::from_uuid(owner), PrincipalKind::Session)
        .await
        .map_err(|e| identity_error(&e))?;
    Ok(principal
        .map(|p| {
            wrapt_authz::effective_classes(&p)
                .iter()
                .filter(|c| *c != DataClass::Secrets)
                .collect()
        })
        .unwrap_or_default())
}

/// Raises the thread's classification to the classes its owner holds now, in its own threads
/// transaction (plan D5). Identity is asked **before** the transaction: asking for its connection
/// while a thread transaction holds one would starve the pool under load (see [`settle`]).
/// Returns the classes the owner holds.
async fn raise_to_owner(
    deps: &ThreadsDeps,
    thread_id: Uuid,
) -> Result<Vec<DataClass>, ThreadsError> {
    let owner = owner_of(deps, thread_id).await?;
    let held = owner_classes(deps, owner).await?;
    raise_to(deps, thread_id, owner, &held).await?;
    Ok(held)
}

/// Raises the thread's classification to `classes` in its own threads transaction, while
/// `owner` still owns it.
async fn raise_to(
    deps: &ThreadsDeps,
    thread_id: Uuid,
    owner: Uuid,
    classes: &[DataClass],
) -> Result<(), ThreadsError> {
    if classes.is_empty() {
        return Ok(());
    }
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (deps, cx, classes) = (deps.clone(), cx.clone(), classes.to_vec());
        Box::pin(async move {
            let mut row = repo::read_system(tx, Which::Id(thread_id), true).await?;
            // A handover since the read: the new owner's classes are raised on their own turn.
            if row.owner_id == owner {
                Service::new(deps)
                    .raise_classes(tx, &cx, &mut row, &classes)
                    .await?;
            }
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

// ---- step 1: intent ---------------------------------------------------------------------

/// Writes the intent in `tx`: `issuing`, `grant_intent_at = now` (an open intent keeps its
/// time), no recorded grant. `None` when the thread has no sandbox yet.
async fn record_intent_tx(
    tx: &mut Tx,
    cx: &Ctx,
    thread: Uuid,
    number: i64,
) -> Result<Option<Intent>, Failure> {
    let row = sqlx::query(
        "UPDATE threads.sandbox SET
            grant_intent_at = CASE WHEN grant_state = 'issuing' AND grant_intent_at IS NOT NULL
                                   THEN grant_intent_at ELSE $2 END,
            grant_state = 'issuing', grant_id = NULL, updated_at = $2
         WHERE thread_id = $1 RETURNING id, generation, grant_intent_at",
    )
    .bind(thread)
    .bind(cx.now())
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(Intent {
        thread: ThreadId::from_uuid(thread),
        key: format!("TH-{number}"),
        sandbox: row.try_get("id")?,
        generation: row.try_get("generation")?,
        at: row.try_get("grant_intent_at")?,
    }))
}

/// Step 1 in its own transaction: records the intent to issue a grant for the thread. `None`
/// for a guest's thread (no grant) or a thread without a sandbox. A retry finds the open intent
/// and keeps its time.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown key, [`ThreadsError::Unavailable`] otherwise.
pub async fn record_intent(
    deps: &ThreadsDeps,
    thread_key: &str,
) -> Result<Option<Intent>, ThreadsError> {
    let which = repo::parse_key(thread_key).ok_or(ThreadsError::NotFound)?;
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let cx = cx.clone();
        let deps = deps.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, which, true).await?;
            if owner_is_guest(&deps, row.owner_id).await? {
                return Ok::<_, Failure>(None);
            }
            record_intent_tx(tx, &cx, row.id, row.number).await
        })
    })
    .await
    .map_err(ThreadsError::from)
}

// ---- step 2: issue or adopt -------------------------------------------------------------

/// Whether `grant` is what the intent would have issued.
fn matches_intent(grant: &AgentGrant, owner: Uuid, subject: &str, intent: &Intent) -> bool {
    grant.on_behalf_of.as_uuid() == owner
        && grant.subject.to_string() == subject
        && grant.created_at >= intent.at
}

async fn issue_in_identity(
    deps: &ThreadsDeps,
    basis: &Basis,
    intent: &Intent,
) -> Result<GrantId, ThreadsError> {
    let cx = system(deps);
    let grants = deps.identity.agent_grants();
    let (subject, scopes, classes, toolsets, policies, tools, resource_limit, expires_at) =
        match &basis.run {
            // A loop run: exactly the run's access, no resource limit, ends with the run (AG6d D5).
            Some(run) => (
                basis.subject.parse::<Ref>().map_err(unavailable)?,
                run.scopes.clone(),
                run.data_classes.clone(),
                run.toolsets.clone(),
                run.policies.clone(),
                Some(run.tools.clone()),
                None,
                run.expires_at.min(plus(cx.now(), MAX_LIFE_SECS)),
            ),
            None => {
                // The thread's classes the owner still holds: never more than the thread
                // carries, so the classification is not behind the grant, and never more than
                // the owner holds.
                let held = owner_classes(deps, basis.owner).await?;
                let granted: Vec<DataClass> = basis
                    .classes
                    .iter()
                    .copied()
                    .filter(|c| held.contains(c))
                    .collect();
                let access = access_for(&deps.granted_modules(), &granted);
                let subject = subject(basis.number)?;
                let limit = ResourceLimit::new([LimitedEntity {
                    module: "threads".to_owned(),
                    id: basis.thread_id,
                    reference: subject.clone(),
                }]);
                (
                    subject,
                    scopes_of(&access)?,
                    classes_of(&access),
                    access.toolsets,
                    access.policies,
                    None,
                    Some(limit),
                    plus(cx.now(), TTL_SECS),
                )
            }
        };
    for attempt in 0..2 {
        match grants.latest_for_sandbox(&cx, &intent.sandbox).await {
            Ok(found) if is_live(&found, cx.now()) => {
                if matches_intent(&found, basis.owner, &basis.subject, intent) {
                    return Ok(found.id);
                }
                grants
                    .revoke(&cx, found.id, "stale_grant")
                    .await
                    .map_err(|e| identity_error(&e))?;
            }
            Ok(_) | Err(IdentityError::NotFound) => {}
            Err(e) => return Err(identity_error(&e)),
        }
        let new = NewAgentGrant {
            tools: tools.clone(),
            on_behalf_of: UserId::from_uuid(basis.owner),
            subject: subject.clone(),
            scopes: scopes.clone(),
            data_classes: classes.clone(),
            resource_limit: resource_limit.clone(),
            toolsets: toolsets.clone(),
            policies: policies.clone(),
            binding: Binding::Sandbox,
            sandbox_id: Some(intent.sandbox.clone()),
            expires_at,
            project_id: basis.project,
        };
        let mut tx = Tx::begin(&deps.db, IDENTITY, &cx)
            .await
            .map_err(unavailable)?;
        match grants.issue(&mut tx, &cx, new).await {
            Ok(grant) => {
                tx.commit().await.map_err(unavailable)?;
                return Ok(grant.id);
            }
            Err(e) => {
                let _ = tx.rollback().await;
                // Someone issued between our look and our insert: look again and adopt.
                if attempt == 0 && matches!(e, IdentityError::Conflict(_)) {
                    continue;
                }
                return Err(identity_error(&e));
            }
        }
    }
    Err(ThreadsError::Unavailable)
}

/// Step 2: issues the grant for an open intent, or adopts the live grant of the sandbox when it
/// matches (same owner, same subject, created at or after the intent). A live grant that does
/// not match is revoked first.
///
/// # Errors
/// [`ThreadsError::AgentsFrozen`] while agents are frozen, [`ThreadsError::Unavailable`] when
/// identity fails.
pub async fn issue(deps: &ThreadsDeps, intent: &Intent) -> Result<GrantId, ThreadsError> {
    let thread = intent.thread.as_uuid();
    // The classification first, then the grant: it is never behind what the grant carries.
    let mut basis = read_basis(deps, thread).await?;
    if let Some(run) = &basis.run {
        // A loop run's grant carries the run's classes, not every class its owner holds.
        raise_to(deps, thread, basis.owner, &run.data_classes).await?;
    } else {
        raise_to_owner(deps, thread).await?;
        basis = read_basis(deps, thread).await?;
    }
    issue_in_identity(deps, &basis, intent).await
}

async fn read_basis(deps: &ThreadsDeps, thread: Uuid) -> Result<Basis, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread), false).await?;
            basis(tx, &row).await
        })
    })
    .await
    .map_err(ThreadsError::from)
}

// ---- step 3: record ---------------------------------------------------------------------

/// Stores the grant id when the intent is still current.
async fn record_tx(
    tx: &mut Tx,
    cx: &Ctx,
    intent: &Intent,
    grant: GrantId,
    status: ThreadStatus,
) -> Result<Recorded, Failure> {
    let row = sqlx::query(
        "SELECT generation, grant_state, grant_id FROM threads.sandbox WHERE thread_id = $1 FOR UPDATE",
    )
    .bind(intent.thread.as_uuid())
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return Ok(Recorded::Revoked);
    };
    let generation: i64 = row.try_get("generation")?;
    let state: String = row.try_get("grant_state")?;
    let recorded: Option<Uuid> = row.try_get("grant_id")?;
    if state == "live" && recorded == Some(grant.as_uuid()) && bearing(status) {
        // Another settler recorded the very same grant first.
        return Ok(Recorded::Live);
    }
    if generation != intent.generation || state != "issuing" || !bearing(status) {
        return Ok(Recorded::Revoked);
    }
    sqlx::query(
        "UPDATE threads.sandbox SET grant_state = 'live', grant_id = $2, updated_at = $3
         WHERE thread_id = $1",
    )
    .bind(intent.thread.as_uuid())
    .bind(grant.as_uuid())
    .bind(cx.now())
    .execute(&mut **tx)
    .await?;
    Ok(Recorded::Live)
}

/// Step 3: records `grant` for the intent **only if** the sandbox still has the intent's
/// generation, the thread still holds a grant-bearing status and the intent is open. Otherwise
/// the grant is revoked at once and [`Recorded::Revoked`] is returned.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the store or identity fails.
pub async fn record(
    deps: &ThreadsDeps,
    intent: &Intent,
    grant: GrantId,
) -> Result<Recorded, ThreadsError> {
    let cx = system(deps);
    let thread = intent.thread.as_uuid();
    let recorded = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let cx = cx.clone();
        let intent = intent.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread), true).await?;
            record_tx(tx, &cx, &intent, grant, row.status).await
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    if recorded == Recorded::Revoked {
        revoke_quietly(deps, grant, "stale_intent").await?;
    }
    Ok(recorded)
}

async fn revoke_quietly(
    deps: &ThreadsDeps,
    grant: GrantId,
    reason: &str,
) -> Result<(), ThreadsError> {
    match deps
        .identity
        .agent_grants()
        .revoke(&system(deps), grant, reason)
        .await
    {
        Ok(()) | Err(IdentityError::NotFound) => Ok(()),
        Err(e) => Err(identity_error(&e)),
    }
}

// ---- the hook ---------------------------------------------------------------------------

/// Revokes the latest grant of the sandbox when it is live, whatever id is recorded, and clears
/// the thread's grant record. Returns whether a live grant was revoked.
async fn revoke_in(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    thread: &ThreadRow,
    cause: &str,
) -> Result<bool, ThreadsError> {
    let sys = system(deps);
    let sandbox = sandbox_of(thread.number)?;
    let revoked = match deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&sys, &sandbox)
        .await
    {
        Ok(found) if is_live(&found, sys.now()) => {
            deps.identity
                .agent_grants()
                .revoke(&sys, found.id, &revoke_reason(cause))
                .await
                .map_err(|e| identity_error(&e))?;
            true
        }
        Ok(_) | Err(IdentityError::NotFound) => false,
        Err(e) => return Err(identity_error(&e)),
    };
    sqlx::query(
        "UPDATE threads.sandbox SET grant_state = 'none', grant_id = NULL, updated_at = $2
         WHERE thread_id = $1 AND grant_state <> 'none'",
    )
    .bind(thread.id)
    .bind(cx.now())
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(revoked)
}

/// Records the intent inside the caller's transaction. The grant itself is issued after that
/// transaction commits ([`settle`]): issuing needs identity's own connection, and holding the
/// thread transaction's connection while asking for a second one would starve the pool under
/// load. Until [`settle`] has run, the sandbox is `issuing` and the control plane is not told to
/// start it. A guest's thread gets no grant.
async fn intent_in(
    _deps: &ThreadsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    thread: &ThreadRow,
) -> Result<(), ThreadsError> {
    record_intent_tx(tx, cx, thread.id, thread.number)
        .await
        .map_err(ThreadsError::from)?;
    Ok(())
}

/// Applies a grant change inside the lifecycle transaction (plan D8). `thread` carries the
/// status the caller has just decided; a grant is recorded only for a grant-bearing one.
///
/// # Errors
/// [`ThreadsError::AgentsFrozen`] when issuing while agents are frozen,
/// [`ThreadsError::Unavailable`] when identity fails.
pub(crate) async fn apply(
    deps: &ThreadsDeps,
    tx: &mut Tx,
    cx: &Ctx,
    thread: &ThreadRow,
    change: GrantChange,
) -> Result<(), ThreadsError> {
    match change {
        GrantChange::Issue => intent_in(deps, tx, cx, thread).await,
        GrantChange::Revoke(cause) => revoke_in(deps, tx, cx, thread, cause).await.map(drop),
    }
}

/// Revokes the live grant of a thread's sandbox in its own transaction. Returns whether one was
/// live. For the control plane's detach and terminate reports and for tests.
///
/// # Errors
/// [`ThreadsError::NotFound`] for an unknown key, [`ThreadsError::Unavailable`] otherwise.
pub async fn revoke_for_sandbox(
    deps: &ThreadsDeps,
    thread_key: &str,
    cause: &str,
) -> Result<bool, ThreadsError> {
    let which = repo::parse_key(thread_key).ok_or(ThreadsError::NotFound)?;
    let cx = system(deps);
    let cause = cause.to_owned();
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        let cx = cx.clone();
        let cause = cause.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, which, true).await?;
            Ok::<_, Failure>(revoke_in(&deps, tx, &cx, &row, &cause).await?)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

// ---- reconcile --------------------------------------------------------------------------

struct Candidate {
    thread_id: Uuid,
    number: i64,
    /// The grant subject the thread's grant must have.
    subject: String,
    owner: Uuid,
    status: ThreadStatus,
    state: String,
    grant_id: Option<Uuid>,
    intent_at: Option<Timestamp>,
}

async fn candidates(deps: &ThreadsDeps, cx: &Ctx) -> Result<Vec<Candidate>, ThreadsError> {
    let since = plus(cx.now(), -24 * 3600);
    retry_tx(&deps.db, SCHEMA, cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT t.id, t.number, t.owner_id, t.status, s.grant_state, s.grant_id,
                        s.grant_intent_at,
                        CASE WHEN t.kind = 'loop_run' AND t.loop_run_ref IS NOT NULL
                             THEN t.loop_run_ref ELSE 'TH-' || t.number::text END AS subject
                 FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                 WHERE t.deleted_at IS NULL AND (s.grant_state <> 'none' OR s.updated_at > $1)
                 ORDER BY s.updated_at DESC LIMIT $2",
            )
            .bind(since)
            .bind(BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let status: String = r.try_get("status")?;
                out.push(Candidate {
                    thread_id: r.try_get("id")?,
                    number: r.try_get("number")?,
                    subject: r.try_get("subject")?,
                    owner: r.try_get("owner_id")?,
                    status: status.parse().map_err(|_| sqlx::Error::ColumnDecode {
                        index: "status".into(),
                        source: "unknown status".into(),
                    })?,
                    state: r.try_get("grant_state")?,
                    grant_id: r.try_get("grant_id")?,
                    intent_at: r.try_get("grant_intent_at")?,
                });
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

enum Outcome {
    Nothing,
    Adopted,
    Revoked,
    RevokedAndIssued,
    Issued,
}

async fn reconcile_one(deps: &ThreadsDeps, c: &Candidate) -> Result<Outcome, ThreadsError> {
    let sys = system(deps);
    let now = sys.now();
    let sandbox = sandbox_of(c.number)?;
    let found = match deps
        .identity
        .agent_grants()
        .latest_for_sandbox(&sys, &sandbox)
        .await
    {
        Ok(g) if is_live(&g, now) => Some(g),
        Ok(_) | Err(IdentityError::NotFound) => None,
        Err(e) => return Err(identity_error(&e)),
    };
    let held = bearing(c.status);
    let settled = c.intent_at.is_none_or(|at| plus(at, GRACE_SECS) <= now);

    if let Some(g) = found {
        let wrong_owner = g.on_behalf_of.as_uuid() != c.owner;
        let wrong_subject = g.subject.to_string() != c.subject;
        let predates = c.state == "issuing" && c.intent_at.is_some_and(|at| g.created_at < at);
        if !held || wrong_owner || wrong_subject || (predates && settled) {
            revoke_quietly(deps, g.id, "reconcile_stale").await?;
            clear_record(deps, c).await?;
            if held && finish_intent(deps, c).await? {
                return Ok(Outcome::RevokedAndIssued);
            }
            return Ok(Outcome::Revoked);
        }
        let recorded = c.state == "live" && c.grant_id == Some(g.id.as_uuid());
        if !recorded && settled {
            // A matching live grant that never got recorded: adopt it.
            adopt(deps, c, g.id).await?;
            return Ok(Outcome::Adopted);
        }
        return Ok(Outcome::Nothing);
    }

    // No live grant.
    match (c.state.as_str(), held) {
        ("issuing", true) if settled => Ok(if finish_intent(deps, c).await? {
            Outcome::Issued
        } else {
            Outcome::Nothing
        }),
        ("issuing" | "live" | "revoking", false) | ("live", true) => {
            // Nothing live remains: the record must not claim otherwise.
            clear_record(deps, c).await?;
            Ok(Outcome::Nothing)
        }
        _ => Ok(Outcome::Nothing),
    }
}

/// Sets the thread's grant record to `none`.
async fn clear_record(deps: &ThreadsDeps, c: &Candidate) -> Result<(), ThreadsError> {
    let cx = system(deps);
    let id = c.thread_id;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let now = cx.now();
        Box::pin(async move {
            sqlx::query(
                "UPDATE threads.sandbox SET grant_state = 'none', grant_id = NULL, updated_at = $2
                 WHERE thread_id = $1",
            )
            .bind(id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Runs a fresh intent, issue and record for a thread that needs a grant. Returns whether a
/// grant was recorded.
async fn finish_intent(deps: &ThreadsDeps, c: &Candidate) -> Result<bool, ThreadsError> {
    let key = format!("TH-{}", c.number);
    let Some(intent) = record_intent(deps, &key).await? else {
        return Ok(false);
    };
    let grant = issue(deps, &intent).await?;
    Ok(record(deps, &intent, grant).await? == Recorded::Live)
}

/// Records a matching live grant that was never recorded.
async fn adopt(deps: &ThreadsDeps, c: &Candidate, grant: GrantId) -> Result<(), ThreadsError> {
    let cx = system(deps);
    let thread = c.thread_id;
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let now = cx.now();
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread), true).await?;
            if bearing(row.status) {
                sqlx::query(
                    "UPDATE threads.sandbox SET grant_state = 'live', grant_id = $2, updated_at = $3
                     WHERE thread_id = $1",
                )
                .bind(thread)
                .bind(grant.as_uuid())
                .bind(now)
                .execute(&mut **tx)
                .await?;
            }
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// The job `threads.grants.reconcile`: checks every recent sandbox against the invariants in the
/// module docs. Idempotent; a failure on one thread is logged and the rest go on.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the candidates cannot be read.
pub async fn reconcile(deps: &ThreadsDeps) -> Result<ReconcileSummary, ThreadsError> {
    let cx = system(deps);
    let mut summary = ReconcileSummary::default();
    for c in candidates(deps, &cx).await? {
        match reconcile_one(deps, &c).await {
            Ok(Outcome::Nothing) => {}
            Ok(Outcome::Adopted) => summary.adopted += 1,
            Ok(Outcome::Revoked) => summary.revoked += 1,
            Ok(Outcome::RevokedAndIssued) => {
                summary.revoked += 1;
                summary.issued += 1;
            }
            Ok(Outcome::Issued) => summary.issued += 1,
            Err(e) => {
                tracing::warn!(error = %e, "grant reconcile failed for one thread");
            }
        }
    }
    Ok(summary)
}

// ---- renewal ----------------------------------------------------------------------------

/// The job `threads.grants.renew`: extends the expiry of every live grant that has less than
/// six hours left to 12 hours from now (never beyond seven days after it was created); a grant
/// that cannot be extended that far is rotated (revoked and issued again).
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the live grants cannot be read.
pub async fn renew(deps: &ThreadsDeps) -> Result<RenewSummary, ThreadsError> {
    let cx = system(deps);
    let live: Vec<(Uuid, Uuid)> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT t.id, s.grant_id FROM threads.sandbox s
                 JOIN threads.thread t ON t.id = s.thread_id
                 WHERE s.grant_state = 'live' AND s.grant_id IS NOT NULL
                   AND t.status IN ('provisioning', 'resuming', 'idle', 'running')
                   AND t.kind <> 'loop_run'
                 LIMIT $1",
            )
            .bind(BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let mut out = Vec::new();
            for r in rows {
                out.push((r.try_get("id")?, r.try_get("grant_id")?));
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut summary = RenewSummary::default();
    let grants = deps.identity.agent_grants();
    for (thread_id, grant_id) in live {
        let now = cx.now();
        let current = match grants.get(&cx, GrantId::from_uuid(grant_id)).await {
            Ok(g) if is_live(&g, now) => g,
            Ok(_) | Err(IdentityError::NotFound) => continue,
            Err(e) => {
                tracing::warn!(error = %identity_error(&e), "grant renewal could not read a grant");
                continue;
            }
        };
        // A class the owner gained reaches a running thread within one run (plan D4): the
        // classification is raised first, then the grant is amended.
        match sync_classes(deps, thread_id, &current).await {
            Ok(true) => summary.reclassified += 1,
            Ok(false) => {}
            Err(e) => tracing::warn!(error = %e, "grant class sync failed for one thread"),
        }
        if current.expires_at >= plus(now, RENEW_BELOW_SECS) {
            continue;
        }
        let cap = plus(current.created_at, MAX_LIFE_SECS);
        if cap < plus(now, RENEW_BELOW_SECS) {
            match rotate(deps, thread_id).await {
                Ok(true) => summary.rotated += 1,
                Ok(false) => {}
                Err(e) => tracing::warn!(error = %e, "grant rotation failed for one thread"),
            }
            continue;
        }
        match renew_grant(deps, &cx, &current).await {
            Ok(()) => summary.renewed += 1,
            Err(IdentityError::GrantRevoked | IdentityError::NotFound) => {}
            Err(e) => {
                tracing::warn!(error = %identity_error(&e), "grant renewal failed for one thread");
            }
        }
    }
    Ok(summary)
}

/// Raises the thread's classification to the classes its owner holds now, in a threads
/// transaction, and then amends the live grant to carry the thread's classes the owner holds
/// (plan D4, D5: the classification is never behind the grant). A class the owner lost stays in
/// the grant: identity intersects the grant with the owner's current classes per request.
/// Returns whether the grant was amended.
async fn sync_classes(
    deps: &ThreadsDeps,
    thread_id: Uuid,
    current: &AgentGrant,
) -> Result<bool, ThreadsError> {
    let cx = system(deps);
    let held = raise_to_owner(deps, thread_id).await?;
    let (carried, agent, local) = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread_id), false).await?;
            let local = crate::pool::is_local_model(row.agent, &row.model);
            Ok::<_, Failure>((row.class_set()?, row.agent, local))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut target: BTreeSet<DataClass> = current.data_classes.iter().copied().collect();
    if agent == wrapt_threads_api::ThreadAgent::Opencode {
        // Never into an OpenCode grant (B1); a thread whose owner now holds a class stops, and
        // the suspend scrubs its API key before the lease is released. One on a local model has no
        // key and runs on, its grant still without a class (OS5d-1 D6).
        if !held.is_empty() && !local {
            stop_for_data_class(deps, thread_id).await?;
        }
    } else {
        target.extend(carried.into_iter().filter(|c| held.contains(c)));
    }
    // Every installed module is readable by every interactive thread (plan D4): a grant issued
    // before the source switches were removed gains the scopes and toolsets it lacks. Nothing
    // is ever removed. (Loop-run threads are not in the renewal batch: they keep the run's access.)
    let access = access_for(&deps.granted_modules(), &[]);
    let mut scopes: BTreeSet<Scope> = current.scopes.iter().copied().collect();
    scopes.extend(scopes_of(&access)?);
    let mut toolsets: BTreeSet<String> = current.toolsets.iter().cloned().collect();
    toolsets.extend(access.toolsets);
    if target.len() == current.data_classes.len()
        && scopes.len() == current.scopes.len()
        && toolsets.len() == current.toolsets.len()
    {
        return Ok(false);
    }
    match deps
        .identity
        .agent_grants()
        .amend(
            &cx,
            current.id,
            AgentAmendment {
                scopes: scopes.into_iter().collect(),
                data_classes: target.into_iter().collect(),
                toolsets: toolsets.into_iter().collect(),
                policies: current.policies.clone(),
                expires_at: current.expires_at,
            },
        )
        .await
    {
        Ok(_) => Ok(true),
        Err(IdentityError::GrantRevoked | IdentityError::NotFound) => Ok(false),
        Err(e) => Err(identity_error(&e)),
    }
}

/// The reason an OpenCode thread is suspended when its owner gains a restricted class.
pub(crate) const DATA_CLASS_STOP_REASON: &str = "endpoint_data_class";

/// The note an OpenCode thread shows when it is suspended for a restricted class.
pub(crate) const DATA_CLASS_STOP_NOTE: &str = "Paused: you now have access to restricted data, which OpenCode's API-key accounts may not receive. Continue in a new thread with Claude Code or Codex.";

/// Suspends an OpenCode thread whose owner gained a restricted data class (ADR-0118 decision 5,
/// D11; OS5c-1 review B1): the normal suspend, so threadd stops the driver and scrubs the API key
/// before the lease is released, a `threads.thread.suspended` event and a note in the thread. A
/// thread that is already stopping or stopped is left as it is.
async fn stop_for_data_class(deps: &ThreadsDeps, thread_id: Uuid) -> Result<(), ThreadsError> {
    let cx = system(deps);
    let service = Service::new(deps.clone());
    let appended = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (service, cx) = (service.clone(), cx.clone());
        Box::pin(async move {
            let mut row = repo::read_system(tx, Which::Id(thread_id), true).await?;
            let extra = crate::service::transition::Extra {
                reason: DATA_CLASS_STOP_REASON,
                ..crate::service::transition::Extra::default()
            };
            let applied = service
                .transition(
                    tx,
                    &cx,
                    &mut row,
                    crate::lifecycle::Input::StopRequested,
                    &extra,
                )
                .await?;
            if !applied.changed {
                return Ok::<_, Failure>(None);
            }
            crate::service::emit_for(
                &service.deps.events,
                tx,
                &row,
                "threads.thread.suspended",
                &wrapt_threads_api::ThreadSuspendedV1 {
                    by: None,
                    reason: DATA_CLASS_STOP_REASON.into(),
                    admins: Vec::new(),
                    title: None,
                },
            )
            .await?;
            let generation: i64 =
                sqlx::query_scalar("SELECT generation FROM threads.sandbox WHERE thread_id = $1")
                    .bind(row.id)
                    .fetch_optional(&mut **tx)
                    .await?
                    .unwrap_or(0);
            let note = crate::chat::append_system(
                tx,
                row.id,
                row.number,
                generation,
                cx.now(),
                DATA_CLASS_STOP_REASON,
                DATA_CLASS_STOP_NOTE,
            )
            .await?;
            Ok(Some(note))
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    if let Some(note) = appended {
        crate::chat::publish(deps, std::slice::from_ref(&note)).await;
    }
    Ok(())
}

/// Extends one grant's expiry to 12 hours from now, never beyond seven days after it was created.
/// `seen` is the grant as an earlier read showed it; only its id and creation time are used.
///
/// # Errors
/// The identity error of the amendment.
#[doc(hidden)]
pub async fn renew_grant(
    deps: &ThreadsDeps,
    cx: &Ctx,
    seen: &AgentGrant,
) -> Result<(), IdentityError> {
    let cap = plus(seen.created_at, MAX_LIFE_SECS);
    let wanted = plus(cx.now(), TTL_SECS);
    let expires_at = if wanted < cap { wanted } else { cap };
    // Expiry only: the access is read under the grant's row lock, never copied from `seen`.
    deps.identity
        .agent_grants()
        .renew_expiry(cx, seen.id, expires_at)
        .await
        .map(|_| ())
}

/// Revokes and issues again in one thread transaction.
async fn rotate(deps: &ThreadsDeps, thread_id: Uuid) -> Result<bool, ThreadsError> {
    let cx = system(deps);
    let rotated = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let deps = deps.clone();
        let cx = cx.clone();
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread_id), true).await?;
            if !bearing(row.status) {
                return Ok::<_, Failure>(false);
            }
            revoke_in(&deps, tx, &cx, &row, "rotated").await?;
            intent_in(&deps, tx, &cx, &row).await?;
            Ok::<_, Failure>(true)
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    if rotated {
        settle(deps).await?;
    }
    Ok(rotated)
}

async fn owner_of(deps: &ThreadsDeps, thread: Uuid) -> Result<Uuid, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let row = repo::read_system(tx, Which::Id(thread), false).await?;
            Ok::<_, Failure>(row.owner_id)
        })
    })
    .await
    .map_err(ThreadsError::from)
}

// ---- settle -----------------------------------------------------------------------------

/// Finishes every open intent: issues (or adopts) the grant and records it. Called after the
/// transaction that made the intent has committed (by [`crate::service`] after each mutating
/// call, by the dispatcher and by the reconcile job), so it never holds a thread transaction
/// while identity works. A thread that no longer holds a grant-bearing status just has its
/// intent closed. Returns how many grants were recorded.
///
/// Failures are logged and left for the next run; a frozen fleet ([`ThreadsError::AgentsFrozen`])
/// leaves the intent open, so the sandbox is not started until agents are unfrozen.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the open intents cannot be read.
pub async fn settle(deps: &ThreadsDeps) -> Result<usize, ThreadsError> {
    struct Open {
        thread: Uuid,
        number: i64,
        status: ThreadStatus,
        sandbox: String,
        generation: i64,
        at: Timestamp,
    }
    let cx = system(deps);
    let open: Vec<Open> = retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT t.id AS thread_id, t.number, t.status, s.id, s.generation, s.grant_intent_at
                 FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                 WHERE s.grant_state = 'issuing' AND s.grant_intent_at IS NOT NULL
                 ORDER BY s.grant_intent_at LIMIT $1",
            )
            .bind(BATCH)
            .fetch_all(&mut **tx)
            .await?;
            let mut out = Vec::with_capacity(rows.len());
            for r in rows {
                let status: String = r.try_get("status")?;
                out.push(Open {
                    thread: r.try_get("thread_id")?,
                    number: r.try_get("number")?,
                    status: status.parse().map_err(|_| sqlx::Error::ColumnDecode {
                        index: "status".into(),
                        source: "unknown status".into(),
                    })?,
                    sandbox: r.try_get("id")?,
                    generation: r.try_get("generation")?,
                    at: r.try_get("grant_intent_at")?,
                });
            }
            Ok::<_, Failure>(out)
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    let mut recorded = 0;
    for o in open {
        if !bearing(o.status) {
            let c = Candidate {
                thread_id: o.thread,
                number: o.number,
                subject: String::new(),
                owner: Uuid::nil(),
                status: o.status,
                state: "issuing".to_owned(),
                grant_id: None,
                intent_at: Some(o.at),
            };
            if let Err(e) = clear_record(deps, &c).await {
                tracing::warn!(error = %e, "closing a grant intent failed");
            }
            continue;
        }
        let intent = Intent {
            thread: ThreadId::from_uuid(o.thread),
            key: format!("TH-{}", o.number),
            sandbox: o.sandbox,
            generation: o.generation,
            at: o.at,
        };
        match owner_of(deps, o.thread).await {
            Ok(owner) => match owner_is_guest(deps, owner).await {
                Ok(true) => {
                    // Identity refuses guests a grant: the thread runs without one.
                    let c = Candidate {
                        thread_id: o.thread,
                        number: o.number,
                        subject: String::new(),
                        owner,
                        status: o.status,
                        state: "issuing".to_owned(),
                        grant_id: None,
                        intent_at: Some(o.at),
                    };
                    if let Err(e) = clear_record(deps, &c).await {
                        tracing::warn!(error = %e, "closing a guest's grant intent failed");
                    }
                    continue;
                }
                Ok(false) => {}
                Err(e) => {
                    tracing::warn!(error = %e, "reading a thread owner failed; the grant is retried");
                    continue;
                }
            },
            Err(e) => {
                tracing::warn!(error = %e, "reading a thread owner failed; the grant is retried");
                continue;
            }
        }
        let outcome = async {
            let grant = issue(deps, &intent).await?;
            record(deps, &intent, grant).await
        }
        .await;
        match outcome {
            Ok(Recorded::Live) => recorded += 1,
            Ok(Recorded::Revoked) => {}
            Err(e) => tracing::warn!(error = %e, "issuing an agent grant failed; it is retried"),
        }
    }
    Ok(recorded)
}

// ---- binding the grants issued before projects --------------------------------------------

/// The `threads.migration_state` key of the one-time pass that binds the live grants of threads
/// and loop runs to their project.
pub const GRANTS_BOUND_MARKER: &str = "grants_bound_v1";

/// What one pass of [`bind_live_grants`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BindSummary {
    /// Grants bound to their thread's project by this pass.
    pub bound: usize,
    /// Live grants that already had a project (issued by this release, or bound by an earlier
    /// pass).
    pub already: usize,
    /// True when the marker was already `done`: nothing was read.
    pub skipped: bool,
}

/// Whether the one-time binding pass has finished.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when the state cannot be read.
pub async fn grants_bound(deps: &ThreadsDeps) -> Result<bool, ThreadsError> {
    let cx = system(deps);
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let state: Option<String> =
                sqlx::query_scalar("SELECT state FROM threads.migration_state WHERE key = $1")
                    .bind(GRANTS_BOUND_MARKER)
                    .fetch_optional(&mut **tx)
                    .await?;
            Ok::<_, Failure>(state.as_deref() == Some("done"))
        })
    })
    .await
    .map_err(ThreadsError::from)
}

/// Binds every live grant of a thread or loop run that has no project to the project of its thread
/// (ADR-0112 "Agents and tokens": a thread's agent reads that project's data and no other), once.
/// It walks the sandboxes with a live grant in id order in batches, so an interrupted pass starts
/// again where it can make progress (`bind_project` leaves a bound grant alone), and the marker
/// `grants_bound_v1` is written when the walk ends. Personal grants have no thread and stay null.
/// Renewal and rotation keep the binding: renewal changes only the expiry, rotation issues from the
/// thread's project.
///
/// # Errors
/// [`ThreadsError::Unavailable`] when identity or the store fails; the next run converges.
pub async fn bind_live_grants(deps: &ThreadsDeps) -> Result<BindSummary, ThreadsError> {
    if grants_bound(deps).await? {
        return Ok(BindSummary {
            skipped: true,
            ..BindSummary::default()
        });
    }
    let cx = system(deps);
    let mut summary = BindSummary::default();
    let mut after = Uuid::nil();
    loop {
        let batch: Vec<(Uuid, Option<Uuid>, Uuid)> =
            retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
                Box::pin(async move {
                    let rows = sqlx::query(
                        "SELECT t.id, t.platform_project_id, s.grant_id
                         FROM threads.sandbox s JOIN threads.thread t ON t.id = s.thread_id
                         WHERE s.grant_state = 'live' AND s.grant_id IS NOT NULL AND t.id > $1
                         ORDER BY t.id LIMIT $2",
                    )
                    .bind(after)
                    .bind(BATCH)
                    .fetch_all(&mut **tx)
                    .await?;
                    let mut out = Vec::with_capacity(rows.len());
                    for r in rows {
                        out.push((
                            r.try_get("id")?,
                            r.try_get("platform_project_id")?,
                            r.try_get("grant_id")?,
                        ));
                    }
                    Ok::<_, Failure>(out)
                })
            })
            .await
            .map_err(ThreadsError::from)?;
        let full = i64::try_from(batch.len()).is_ok_and(|n| n >= BATCH);
        for (thread, project, grant) in &batch {
            after = *thread;
            // A thread the backfill has not reached yet belongs to the first project.
            let project = project.unwrap_or(wrapt_projects_api::DEFAULT_PROJECT_ID);
            match deps
                .identity
                .agent_grants()
                .bind_project(&cx, GrantId::from_uuid(*grant), project)
                .await
            {
                Ok(true) => summary.bound += 1,
                Ok(false) => summary.already += 1,
                Err(IdentityError::NotFound) => {}
                Err(e) => return Err(identity_error(&e)),
            }
        }
        if !full {
            break;
        }
    }
    retry_tx(&deps.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            sqlx::query(
                "INSERT INTO threads.migration_state (key, state) VALUES ($1, 'done')
                 ON CONFLICT (key) DO UPDATE SET state = 'done', updated_at = now()",
            )
            .bind(GRANTS_BOUND_MARKER)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
    .map_err(ThreadsError::from)?;
    Ok(summary)
}
