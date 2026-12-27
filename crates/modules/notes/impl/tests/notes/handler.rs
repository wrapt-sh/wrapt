//! The `notes.edit` ApplyHandler (plan D14, WK2a H3): the six obligations of the module author
//! guide section 5 against the real handler, reviewer edits, the policy floor, redaction, the
//! revert and the call from a process that is not the collaboration leader.

#![allow(
    clippy::semicolon_if_nothing_returned,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::needless_pass_by_value
)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::PolicyMode;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_notes::collab::{CollabHooks, CommitFault, CommitSite, DocOps};
use wrapt_notes_api::{
    AgentPolicy, ContentFormat, EditMode, EditOp, EditRequest, Note, NotePatch, NotesService,
    SpaceRole,
};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Reverted, Settled, Target,
};

use crate::support::collab::{Collab, fast};
use crate::support::{ADMIN, Fx, GUEST, user};

const MAYA: u128 = 2;
const TOM: u128 = 3;

fn replace(old: &str, new: &str) -> EditOp {
    EditOp::StrReplace {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

/// Fails the commit of operations on demand.
struct Faults(Mutex<CommitFault>);

#[async_trait]
impl CollabHooks for Faults {
    fn commit_fault(&self, site: CommitSite, _note: Uuid) -> CommitFault {
        if site == CommitSite::Operation {
            std::mem::take(&mut *self.0.lock().unwrap())
        } else {
            CommitFault::None
        }
    }
}

struct World {
    fx: Fx,
    collab: Option<Collab>,
    service: Arc<dyn NotesService>,
    handler: Arc<dyn ApplyHandler>,
    faults: Arc<Faults>,
    page: Note,
}

impl World {
    /// The handler works through this process's own leader runtime.
    async fn new() -> Self {
        Self::build(true, false).await
    }

    /// The handler runs in a process that is not the leader: every operation goes through the
    /// `doc_request` queue to the leader of the world.
    async fn queued() -> Self {
        Self::build(true, true).await
    }

    /// Nobody leads.
    async fn leaderless() -> Self {
        Self::build(false, true).await
    }

    async fn build(leader: bool, queue_only: bool) -> Self {
        let fx = Fx::new().await;
        let space = fx.workspace("Product").await;
        let page = fx
            .page_with(MAYA, &space, "Plan", "# One\n\nalpha\n\n## Sub\n\nbeta")
            .await;
        let faults = Arc::new(Faults(Mutex::new(CommitFault::None)));
        let mut config = fast();
        let hooks: Arc<dyn CollabHooks> = faults.clone();
        config.hooks = Some(hooks);
        let collab = if leader {
            Some(Collab::leader(&fx.deps, config).await)
        } else {
            None
        };
        let ops = match (&collab, queue_only) {
            (Some(collab), false) => DocOps::with_runtime(collab.rt.clone()),
            _ => DocOps::queue_only(
                fx.test.db().clone(),
                fx.deps.clock.clone(),
                if leader {
                    Duration::from_secs(10)
                } else {
                    Duration::from_millis(300)
                },
            ),
        };
        let service = wrapt_notes::service(fx.deps.clone());
        let handler = wrapt_notes::edit_handler_with(fx.deps.clone(), ops);
        Self {
            fx,
            collab,
            service,
            handler,
            faults,
            page,
        }
    }

    fn note(&self) -> Uuid {
        self.page.id.as_uuid()
    }

    /// A proposal view of `ops` on `page`, proposed by `proposer`.
    fn view_on(&self, page: &Note, proposer: &Ctx, ops: Vec<EditOp>) -> ProposalView {
        ProposalView {
            id: ProposalId::from_uuid(Uuid::now_v7()),
            key: "PC-1".parse().unwrap(),
            kind: "notes.edit".to_owned(),
            class: ProposalClass::LongText,
            state: ProposalState::Pending,
            target: Some(Target {
                reference: page.key.parse::<Ref>().unwrap(),
                id: page.id.as_uuid(),
            }),
            base_version: None,
            payload: json!({"ops": ops, "base_version": null, "reason": "tidy"}),
            edits: None,
            validated: None,
            applied: None,
            proposer: proposer.actor().clone(),
            created_by: proposer.actor().user_id(),
        }
    }

    fn view(&self, proposer: &Ctx, ops: Vec<EditOp>) -> ProposalView {
        self.view_on(&self.page, proposer, ops)
    }

    /// The agent `TH-7` of `user(TOM)`, as it proposes.
    fn proposer(&self) -> Ctx {
        self.fx.agent_cx_as(TOM, "TH-7", PolicyMode::Review, None)
    }

    async fn approver(&self) -> Ctx {
        self.fx.cx_of(MAYA).await
    }

    async fn apply(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        attempt: u64,
    ) -> Result<Applied, ApplyError> {
        self.handler
            .apply(
                cx,
                &ApplyCall {
                    view,
                    edits: None,
                    attempt: Attempt(attempt),
                },
            )
            .await
    }

    async fn revert(
        &self,
        cx: &Ctx,
        view: &ProposalView,
        applied: &Applied,
        attempt: u64,
    ) -> Result<Reverted, ApplyError> {
        self.handler
            .revert(
                cx,
                &RevertCall {
                    view,
                    applied,
                    attempt: Attempt(attempt),
                },
            )
            .await
    }

    async fn body(&self) -> (String, i64) {
        let cx = self.fx.cx_of(MAYA).await;
        let content = self
            .service
            .content(&cx, &self.page.key, ContentFormat::Markdown)
            .await
            .unwrap();
        (
            content.body.as_str().unwrap().to_owned(),
            content.doc_version,
        )
    }

    /// A person edits the page directly.
    async fn person_edits(&self, old: &str, new: &str) {
        let cx = self.fx.cx_of(MAYA).await;
        let ops = vec![replace(old, new)];
        self.service
            .edit(
                &cx,
                &self.page.key,
                EditRequest {
                    ops,
                    mode: EditMode::Auto,
                    base_version: None,
                    reason: None,
                    confidence: None,
                    idempotency_key: None,
                },
            )
            .await
            .unwrap();
    }

    async fn set_policy(&self, policy: Option<AgentPolicy>) {
        let cx = self.fx.cx_of(ADMIN).await;
        self.service
            .update(
                &cx,
                &self.page.key,
                NotePatch {
                    agent_policy: Some(policy),
                    ..NotePatch::default()
                },
                None,
            )
            .await
            .unwrap();
    }

    async fn rows(&self, sql: &'static str) -> Vec<Value> {
        let rows: Vec<(Value,)> = sqlx::query_as(sql)
            .bind(self.note())
            .fetch_all(self.fx.test.admin())
            .await
            .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }

    async fn agent_edits(&self) -> Vec<Value> {
        self.rows(
            "SELECT to_jsonb(e) FROM notes.agent_edit e WHERE note_id = $1 ORDER BY created_at, id",
        )
        .await
    }

    async fn updates(&self) -> Vec<Value> {
        self.rows(
            "SELECT to_jsonb(u) - 'update' FROM notes.doc_update u WHERE note_id = $1 ORDER BY seq",
        )
        .await
    }

    async fn ledger(&self, proposal: ProposalId) -> Vec<Value> {
        let rows: Vec<(Value,)> = sqlx::query_as(
            "SELECT to_jsonb(l) FROM notes.apply_ledger l WHERE proposal_id = $1 ORDER BY operation",
        )
        .bind(proposal.as_uuid())
        .fetch_all(self.fx.test.admin())
        .await
        .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }

    async fn stop(mut self) {
        if let Some(mut collab) = self.collab.take() {
            collab.stop().await;
        }
    }
}

fn certain(error: &ApplyError) -> bool {
    error.is_certain()
}

// ------------------------------------------------------------------------ registration data

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_handler_is_a_long_text_kind_with_the_default_expiry() {
    let w = World::new().await;
    assert_eq!(w.handler.kind(), "notes.edit");
    assert_eq!(w.handler.class(), ProposalClass::LongText);
    assert_eq!(w.handler.expires_after(), None);
    w.stop().await;
}

// ------------------------------------------------------------------------ validate

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reviewer_edit_is_refused_because_a_note_edit_is_approved_as_proposed_or_redone() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let edits = json!({"body": "something else"});
    let error = w
        .handler
        .validate(&w.approver().await, &view, Some(&edits))
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::ValidationFailed,
                ..
            }
        ),
        "{error:?}"
    );
    assert!(certain(&error));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_reports_the_version_the_field_and_the_affected_sections_and_changes_nothing() {
    let w = World::new().await;
    let (_, before_version) = w.body().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let validated = w
        .handler
        .validate(&w.approver().await, &view, None)
        .await
        .unwrap();
    assert_eq!(validated.version, Version::try_from(before_version).ok());
    assert_eq!(validated.fields, vec!["body".to_owned()]);
    assert!(validated.field_classes.is_empty());
    let current = validated.current["body"].as_str().unwrap();
    assert!(current.contains("alpha"), "{current}");
    assert!(
        !current.contains("beta"),
        "only the affected sections: {current}"
    );
    assert_eq!(
        validated.policy_floor, None,
        "the page has the default policy"
    );
    // Nothing was written.
    let (body, version) = w.body().await;
    assert!(body.contains("alpha"));
    assert_eq!(version, before_version);
    assert!(w.agent_edits().await.is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_policy_floor_follows_the_pages_policy_for_agent_proposers_only() {
    let w = World::new().await;
    let agent = w.proposer();
    let person = w.fx.cx_of(TOM).await;
    let approver = w.approver().await;
    let floor = |view: ProposalView| {
        let w = &w;
        let approver = approver.clone();
        async move {
            w.handler
                .validate(&approver, &view, None)
                .await
                .unwrap()
                .policy_floor
        }
    };
    for (policy, agent_floor) in [
        (None, None),
        (Some(AgentPolicy::Direct), None),
        (Some(AgentPolicy::Review), Some(PolicyFloor::Review)),
        (Some(AgentPolicy::ReadOnly), Some(PolicyFloor::Deny)),
    ] {
        w.set_policy(policy).await;
        assert_eq!(
            floor(w.view(&agent, vec![replace("alpha", "gamma")])).await,
            agent_floor,
            "agent on {policy:?}"
        );
        assert_eq!(
            floor(w.view(&person, vec![replace("alpha", "gamma")])).await,
            None,
            "a person on {policy:?}"
        );
    }
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_anchor_that_no_longer_resolves_is_stale_with_the_version_and_the_outline() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    w.person_edits("alpha", "omega").await;
    let (_, version) = w.body().await;
    let error = w
        .handler
        .validate(&w.approver().await, &view, None)
        .await
        .unwrap_err();
    let ApplyError::Stale { current } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(current["doc_version"], json!(version));
    let outline = current["outline"].as_array().unwrap();
    assert!(
        outline.iter().any(|h| h["text"] == "One"),
        "the outline names the headings: {outline:?}"
    );
    assert!(certain(&error));
    w.stop().await;
}

// ------------------------------------------------------------------------ apply

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_attributes_the_change_to_the_proposer_and_the_event_to_the_approver() {
    let w = World::new().await;
    let agent = w.proposer();
    let view = w.view(&agent, vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();

    let (body, version) = w.body().await;
    assert!(body.contains("gamma") && !body.contains("alpha"), "{body}");
    assert_eq!(applied.version, Version::try_from(version).ok());
    assert!(applied.created_ref.is_none() && applied.created_id.is_none());
    let edit_id = applied.inverse["agent_edit_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let records = w.agent_edits().await;
    assert_eq!(records.len(), 1);
    let record = &records[0];
    assert_eq!(record["id"], json!(edit_id));
    assert_eq!(record["proposal_id"], json!(view.id.as_uuid()));
    assert_eq!(record["source_ref"], "TH-7");
    assert_eq!(record["actor"]["type"], "agent");
    assert_eq!(record["actor"]["user_id"], json!(user(TOM).as_uuid()));
    assert!(record["reverted_at"].is_null());

    let last = w.updates().await.pop().unwrap();
    assert_eq!(last["actor_ids"], json!([user(TOM).as_uuid()]));
    assert_eq!(last["agent_edit_id"], json!(edit_id));

    let events = w.fx.events_of("notes.note.edited").await;
    let event = events.last().unwrap();
    assert_eq!(event["actor"]["type"], "user", "the approver is the actor");
    assert_eq!(event["actor"]["user_id"], json!(user(MAYA).as_uuid()));
    assert_eq!(event["payload"]["agent_edit_id"], json!(edit_id));
    assert!(
        event["payload"]["authors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["agent"] == "TH-7" && a["user_id"] == json!(user(TOM).as_uuid())),
        "the agent is an author: {event}"
    );
    // The agent's "before" version was written (NTS-FR-50).
    let kinds = w
        .rows("SELECT to_jsonb(v.kind) FROM notes.version v WHERE note_id = $1")
        .await;
    assert!(kinds.contains(&json!("agent_before")), "{kinds:?}");
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_agent_write_policy_and_the_page_policy_are_not_consulted_by_apply() {
    let w = World::new().await;
    // The agent's own policy is review and the page asks for review: the gate decided that
    // already, and the approver's decision is what applies the edit.
    w.set_policy(Some(AgentPolicy::Review)).await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    w.apply(&w.approver().await, &view, 1).await.unwrap();
    assert!(w.body().await.0.contains("gamma"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agents_automatic_application_obeys_the_pages_policy_at_the_moment_of_writing() {
    let w = World::new().await;
    // The proposal was validated while the page let the agent write directly ...
    w.set_policy(Some(AgentPolicy::Direct)).await;
    let direct_agent = w.fx.agent_cx_as(TOM, "TH-7", PolicyMode::Direct, None);
    let view = w.view(&direct_agent, vec![replace("alpha", "gamma")]);
    w.handler
        .validate(&direct_agent, &view, None)
        .await
        .unwrap();
    let (before, version) = w.body().await;
    // ... and the page policy changed before the automatic application.
    for policy in [AgentPolicy::Review, AgentPolicy::ReadOnly] {
        w.set_policy(Some(policy)).await;
        let error = w.apply(&direct_agent, &view, 1).await.unwrap_err();
        assert!(certain(&error), "{policy:?}: {error:?}");
        assert_eq!(w.body().await, (before.clone(), version), "{policy:?}");
        assert!(w.agent_edits().await.is_empty(), "{policy:?}");
    }
    // A person approving the same proposal is not held to the page policy (ADR-0034).
    w.apply(&w.approver().await, &view, 2).await.unwrap();
    assert!(w.body().await.0.contains("gamma"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_apply_returns_the_recorded_result_even_after_access_was_lost_and_settle_agrees() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let first = w.apply(&approver, &view, 1).await.unwrap();
    let updates = w.updates().await.len();

    assert_eq!(w.apply(&approver, &view, 1).await.unwrap(), first);
    // A caller who has no access to the note, and a later generation: still the recorded result,
    // before any authorization or fence check.
    let outsider = w.fx.cx_of(GUEST).await;
    assert_eq!(w.apply(&outsider, &view, 2).await.unwrap(), first);
    assert_eq!(w.updates().await.len(), updates, "no second change");
    assert_eq!(w.agent_edits().await.len(), 1);
    assert_eq!(w.body().await.0.matches("gamma").count(), 1);

    // `settle` after the commit returns the original result and does not authorize.
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Apply, Attempt(9))
            .await
            .unwrap(),
        Settled::Applied(first)
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settle_before_any_commit_fences_and_a_late_apply_of_that_attempt_changes_nothing() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let (_, version) = w.body().await;

    assert_eq!(
        w.handler
            .settle(view.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    let ledger = w.ledger(view.id).await;
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0]["operation"], "apply");
    assert_eq!(ledger[0]["fenced_through"], 1);
    assert!(ledger[0]["result"].is_null());

    let late = w.apply(&approver, &view, 1).await.unwrap_err();
    assert_eq!(late, ApplyError::Fenced);
    assert!(certain(&late));
    let (body, now) = w.body().await;
    assert!(body.contains("alpha"));
    assert_eq!(now, version);
    assert!(w.agent_edits().await.is_empty());

    // The fence only rises: a lower `through` does not lower it, a later attempt goes through.
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Apply, Attempt(0))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(w.ledger(view.id).await[0]["fenced_through"], 1);
    w.apply(&approver, &view, 2).await.unwrap();
    assert!(w.body().await.0.contains("gamma"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_commit_is_unknown_and_settle_tells_the_truth() {
    let w = World::new().await;
    let approver = w.approver().await;

    // The commit is lost after it happened: the change is there, the answer is unknown, the
    // actor retired, and `settle` returns the recorded result.
    let committed = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    *w.faults.0.lock().unwrap() = CommitFault::FailAfterCommit;
    let error = w.apply(&approver, &committed, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Unknown(_)), "{error:?}");
    assert!(!certain(&error));
    assert_eq!(w.agent_edits().await.len(), 1);
    let settled = w
        .handler
        .settle(committed.id, Operation::Apply, Attempt(1))
        .await
        .unwrap();
    let Settled::Applied(recorded) = settled else {
        panic!("{settled:?}");
    };
    // A retry (a later attempt) returns the same result; nothing is applied twice.
    assert_eq!(w.apply(&approver, &committed, 2).await.unwrap(), recorded);
    assert_eq!(w.agent_edits().await.len(), 1);
    assert_eq!(w.body().await.0.matches("gamma").count(), 1);

    // The commit never happened: unknown as well, nothing changed, and settling fences it.
    let lost = w.view(&w.proposer(), vec![replace("beta", "delta")]);
    *w.faults.0.lock().unwrap() = CommitFault::FailBeforeCommit;
    let error = w.apply(&approver, &lost, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Unknown(_)), "{error:?}");
    assert!(w.body().await.0.contains("beta"));
    assert_eq!(
        w.handler
            .settle(lost.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        w.apply(&approver, &lost, 1).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert!(w.body().await.0.contains("beta"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_checks_the_approvers_write_access_on_every_fresh_call() {
    let w = World::new().await;
    let restricted = w.fx.restricted(MAYA, "Private-ish").await;
    w.fx.member(&restricted, MAYA, TOM, SpaceRole::Commenter)
        .await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Notes", "# H\n\ntext here")
            .await;
    let view = w.view_on(&page, &w.proposer(), vec![replace("text", "x")]);

    // A commenter reads and cannot write.
    let commenter = w.fx.cx_of(TOM).await;
    let error = w.apply(&commenter, &view, 1).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::Forbidden,
                ..
            }
        ),
        "{error:?}"
    );
    // Somebody who cannot see the page cannot tell it exists.
    let stranger = w.fx.cx_of(4).await;
    let error = w.apply(&stranger, &view, 1).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{error:?}"
    );
    // The same for validate: a reader who cannot write is forbidden.
    let error = w
        .handler
        .validate(&commenter, &view, None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::Forbidden,
                ..
            }
        ),
        "{error:?}"
    );
    // Nothing was applied, and the refusals promised that.
    assert!(w.ledger(view.id).await.is_empty());
    let admin = w.fx.cx_of(MAYA).await;
    w.apply(&admin, &view, 1).await.unwrap();
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn apply_is_stale_when_an_anchor_was_removed_and_commits_nothing() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    w.person_edits("alpha", "omega").await;
    let (_, version) = w.body().await;
    let error = w.apply(&approver, &view, 1).await.unwrap_err();
    let ApplyError::Stale { current } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(current["doc_version"], json!(version));
    assert!(current["outline"].is_array());
    assert!(certain(&error));
    assert!(w.agent_edits().await.is_empty());
    assert!(w.body().await.0.contains("omega"));
    assert_eq!(w.body().await.1, version);
    // Staleness is not recorded: after the ledger row's rollback the attempt can run again, and
    // a revised proposal succeeds.
    let revised = w.view(&w.proposer(), vec![replace("omega", "gamma")]);
    w.apply(&approver, &revised, 1).await.unwrap();
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_edit_that_changes_nothing_is_applied_without_a_record_and_reverts_trivially() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "alpha")]);
    let approver = w.approver().await;
    let (_, version) = w.body().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    assert_eq!(applied.version, Version::try_from(version).ok());
    assert!(w.agent_edits().await.is_empty());
    let reverted = w.revert(&approver, &view, &applied, 1).await.unwrap();
    assert_eq!(reverted.version, Version::try_from(version).ok());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proposal_from_a_person_applies_without_an_agent_record_and_cannot_be_reverted() {
    let w = World::new().await;
    let person = w.fx.cx_of(TOM).await;
    let view = w.view(&person, vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    assert!(w.body().await.0.contains("gamma"));
    assert!(applied.inverse["agent_edit_id"].is_null());
    assert!(w.agent_edits().await.is_empty());
    let last = w.updates().await.pop().unwrap();
    assert_eq!(last["actor_ids"], json!([user(TOM).as_uuid()]));
    assert_eq!(
        w.revert(&approver, &view, &applied, 1).await.unwrap_err(),
        ApplyError::Unsupported
    );
    w.stop().await;
}

// ------------------------------------------------------------------------ revert

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn proposal_validate_refuses_more_operations_than_one_call_allows() {
    let w = World::new().await;
    for proposer in [w.proposer(), w.approver().await] {
        for ops in [
            vec![
                EditOp::Append {
                    markdown: "Addition".into()
                };
                wrapt_doc_format::ops::MAX_OPS + 1
            ],
            vec![EditOp::Append {
                markdown: "x".repeat(wrapt_doc_format::ops::MAX_MARKDOWN_BYTES + 1),
            }],
        ] {
            let view = w.view(&proposer, ops);
            let result = w.handler.validate(&proposer, &view, None).await;
            assert!(
                matches!(
                    result,
                    Err(ApplyError::Refused {
                        code: ErrorCode::ValidationFailed,
                        ..
                    })
                ),
                "{result:?}"
            );
        }
    }
    assert!(w.agent_edits().await.is_empty());
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_applied_agent_edit_proposals_share_the_per_source_rate_budget() {
    let w = World::new().await;
    let agent = w.fx.agent_cx_as(TOM, "TH-7", PolicyMode::Direct, None);
    let ops = |count| {
        vec![
            EditOp::Append {
                markdown: "Addition".into()
            };
            count
        ]
    };
    let first = w.view(&agent, ops(20));
    w.apply(&agent, &first, 1).await.unwrap();
    let second = w.view(&agent, ops(20));
    let result = w.apply(&agent, &second, 1).await;
    assert!(
        matches!(
            result,
            Err(ApplyError::Refused {
                code: ErrorCode::RateLimited,
                ..
            })
        ),
        "{result:?}"
    );
    assert_eq!(w.agent_edits().await.len(), 1);
    // A person's approval is neither blocked by nor charged to the source's budget.
    w.apply(&w.approver().await, &second, 2).await.unwrap();
    w.service
        .edit(
            &agent,
            &w.page.key,
            EditRequest {
                ops: ops(10),
                mode: EditMode::Auto,
                base_version: None,
                reason: None,
                confidence: None,
                idempotency_key: Some("shared-direct-budget".into()),
            },
        )
        .await
        .unwrap();
    let fourth = w.view(&agent, ops(1));
    let result = w.apply(&agent, &fourth, 1).await;
    assert!(
        matches!(
            result,
            Err(ApplyError::Refused {
                code: ErrorCode::RateLimited,
                ..
            })
        ),
        "{result:?}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_restores_the_blocks_attributes_to_the_reverter_and_emits_the_event() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    let edit_id = applied.inverse["agent_edit_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let reverter = w.fx.cx_of(TOM).await;
    let reverted = w.revert(&reverter, &view, &applied, 1).await.unwrap();
    let (body, version) = w.body().await;
    assert!(body.contains("alpha") && !body.contains("gamma"), "{body}");
    assert_eq!(reverted.version, Version::try_from(version).ok());

    let record = &w.agent_edits().await[0];
    assert!(!record["reverted_at"].is_null());
    assert_eq!(record["reverted_by"], json!(user(TOM).as_uuid()));
    let last = w.updates().await.pop().unwrap();
    assert_eq!(last["actor_ids"], json!([user(TOM).as_uuid()]));
    assert!(
        last["agent_edit_id"].is_null(),
        "the reversal is the reverter's"
    );
    let events = w.fx.events_of("notes.edit.reverted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["agent_edit_id"], json!(edit_id));
    assert_eq!(events[0]["payload"]["reverted"], 1);
    assert_eq!(events[0]["payload"]["conflicts"], 0);
    assert_eq!(events[0]["actor"]["user_id"], json!(user(TOM).as_uuid()));
    // The history shows it.
    wrapt_testkit::events::drain(&w.fx.events, w.fx.test.db())
        .await
        .unwrap();
    let activity: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind, summary FROM events.activity WHERE subject_id = $1 AND kind = 'edit_reverted'",
    )
    .bind(w.note())
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(activity.len(), 1, "{activity:?}");
    assert!(
        activity[0].1.contains(&format!("[[{}]]", w.page.key)),
        "{activity:?}"
    );

    // The same attempt again: the recorded result, whoever asks; settle agrees.
    let outsider = w.fx.cx_of(GUEST).await;
    assert_eq!(
        w.revert(&outsider, &view, &applied, 1).await.unwrap(),
        reverted
    );
    assert_eq!(w.fx.events_of("notes.edit.reverted").await.len(), 1);
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Revert, Attempt(1))
            .await
            .unwrap(),
        Settled::Reverted(reverted)
    );
    // The apply row is separate from the revert row.
    assert_eq!(w.ledger(view.id).await.len(), 2);
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_proposals_edit_is_listed_with_its_key_and_refuses_the_rest_revert() {
    let w = World::new().await;
    let mut view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    view.key = "PC-7".parse().unwrap();
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    let edit_id: Uuid = applied.inverse["agent_edit_id"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let listed = w.service.edits(&approver, &w.page.key).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].proposal.as_deref(), Some("PC-7"));
    assert!(!listed[0].revertable);
    let error = w
        .service
        .revert_edit(&approver, &w.page.key, edit_id)
        .await
        .unwrap_err();
    let wrapt_notes_api::NotesError::Conflict(detail) = &error else {
        panic!("{error:?}");
    };
    assert!(detail.contains("PC-7"), "{detail}");
    assert!(w.body().await.0.contains("gamma"), "nothing was reverted");
    assert!(w.agent_edits().await[0]["reverted_at"].is_null());

    // It still reverts through the review API.
    w.revert(&approver, &view, &applied, 1).await.unwrap();
    assert!(w.body().await.0.contains("alpha"));
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_is_all_or_nothing_and_names_the_blocks_people_changed_since() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    // A person edits the very block the agent changed.
    w.person_edits("gamma", "delta").await;
    let (before, version) = w.body().await;

    let error = w.revert(&approver, &view, &applied, 1).await.unwrap_err();
    let ApplyError::Conflict { current } = &error else {
        panic!("{error:?}");
    };
    let conflicts = current["conflicts"].as_array().unwrap();
    assert_eq!(conflicts.len(), 1, "{current}");
    assert!(conflicts[0]["markdown"].as_str().unwrap().contains("delta"));
    assert!(conflicts[0].get("block_id").is_some());
    assert!(certain(&error));
    // Nothing changed.
    let (after, now) = w.body().await;
    assert_eq!((after, now), (before, version));
    assert!(w.agent_edits().await[0]["reverted_at"].is_null());
    assert!(w.fx.events_of("notes.edit.reverted").await.is_empty());

    // A reader who cannot write is forbidden, a stranger sees nothing: no conflict text leaks.
    let stranger = w.fx.cx_of(GUEST).await;
    let error = w.revert(&stranger, &view, &applied, 2).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{error:?}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_late_revert_of_a_fenced_attempt_changes_nothing() {
    let w = World::new().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Revert, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        w.revert(&approver, &view, &applied, 1).await.unwrap_err(),
        ApplyError::Fenced
    );
    assert!(w.body().await.0.contains("gamma"));
    let reverted = w.revert(&approver, &view, &applied, 2).await.unwrap();
    assert!(w.body().await.0.contains("alpha"));
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Revert, Attempt(2))
            .await
            .unwrap(),
        Settled::Reverted(reverted)
    );
    w.stop().await;
}

// ------------------------------------------------------------------------ render_diff

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_diff_shows_the_affected_sections_before_and_after_apply() {
    let w = World::new().await;
    let mut view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let long_text = |diff: DiffDoc| match diff {
        DiffDoc::LongText {
            field,
            before_md,
            after_md,
            proposed_md,
        } => {
            assert_eq!(field, "body");
            assert_eq!(proposed_md, None);
            (before_md, after_md)
        }
        other => panic!("{other:?}"),
    };

    // Live: computed from the document now.
    let (before, after) = long_text(w.handler.render_diff(&approver, &view).await.unwrap());
    assert!(
        before.contains("alpha") && !before.contains("beta"),
        "{before}"
    );
    assert!(
        after.contains("gamma") && !after.contains("alpha"),
        "{after}"
    );

    // From validation's values when the proposal carries them.
    view.validated = Some(json!({"body": "recorded at approval\n"}));
    let (before, after) = long_text(w.handler.render_diff(&approver, &view).await.unwrap());
    assert_eq!(before, "recorded at approval\n");
    assert!(after.contains("gamma"));

    // From the recorded edit once applied, whatever happens to the page afterwards.
    view.validated = None;
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    view.state = ProposalState::Applied;
    view.applied = Some(applied);
    w.person_edits("gamma", "delta").await;
    let (before, after) = long_text(w.handler.render_diff(&approver, &view).await.unwrap());
    assert!(before.contains("alpha"), "{before}");
    assert!(
        after.contains("gamma") && !after.contains("delta"),
        "{after}"
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reader_without_access_gets_nothing_from_validate_or_render_diff() {
    let w = World::new().await;
    let restricted = w.fx.restricted(MAYA, "Private-ish").await;
    let page =
        w.fx.page_with(MAYA, &restricted, "Notes", "# H\n\nsecret text")
            .await;
    let view = w.view_on(&page, &w.proposer(), vec![replace("secret", "x")]);
    let stranger = w.fx.cx_of(4).await;

    // Whether the text resolves would tell a stranger what the page says: stale, with nothing.
    let error = w
        .handler
        .validate(&stranger, &view, None)
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Stale { current: json!({}) });
    let missing = w.view_on(&page, &w.proposer(), vec![replace("no such text", "x")]);
    let error = w
        .handler
        .validate(&stranger, &missing, None)
        .await
        .unwrap_err();
    assert_eq!(error, ApplyError::Stale { current: json!({}) });
    let error = w.handler.render_diff(&stranger, &view).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{error:?}"
    );
    // An unreadable page's messages carry no content either.
    assert!(!format!("{error:?}").contains("secret"));
    w.stop().await;
}

// ------------------------------------------------------------------------ not the leader

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_process_that_is_not_the_leader_applies_validates_and_reverts_through_the_queue() {
    let w = World::queued().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;

    let validated = w.handler.validate(&approver, &view, None).await.unwrap();
    assert!(
        validated.current["body"]
            .as_str()
            .unwrap()
            .contains("alpha")
    );
    let applied = w.apply(&approver, &view, 1).await.unwrap();
    assert!(w.body().await.0.contains("gamma"));
    // The recorded result, the fence and the settlement behave the same.
    assert_eq!(w.apply(&approver, &view, 2).await.unwrap(), applied);
    // Certain refusals travel back through the queue as themselves.
    let stranger = w.fx.cx_of(GUEST).await;
    let other = w.view(&w.proposer(), vec![replace("beta", "delta")]);
    let error = w.apply(&stranger, &other, 1).await.unwrap_err();
    assert!(
        matches!(
            &error,
            ApplyError::Refused {
                code: ErrorCode::NotFound,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(
        w.handler
            .settle(other.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert_eq!(
        w.apply(&approver, &other, 1).await.unwrap_err(),
        ApplyError::Fenced
    );
    let gone = w.view(&w.proposer(), vec![replace("alpha", "x")]);
    let error = w.apply(&approver, &gone, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Stale { .. }), "{error:?}");

    w.person_edits("gamma", "delta").await;
    let error = w.revert(&approver, &view, &applied, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Conflict { .. }), "{error:?}");
    w.person_edits("delta", "gamma").await;
    let reverted = w.revert(&approver, &view, &applied, 2).await.unwrap();
    assert!(w.body().await.0.contains("alpha"));
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Revert, Attempt(2))
            .await
            .unwrap(),
        Settled::Reverted(reverted)
    );
    w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_a_leader_apply_is_unknown_and_settle_still_fences() {
    let w = World::leaderless().await;
    let view = w.view(&w.proposer(), vec![replace("alpha", "gamma")]);
    let approver = w.approver().await;
    let error = w.apply(&approver, &view, 1).await.unwrap_err();
    assert!(matches!(error, ApplyError::Unknown(_)), "{error:?}");
    assert!(!certain(&error));
    assert!(w.agent_edits().await.is_empty());
    // The shell settles through the ledger alone: no actor, no authorization, no leader.
    assert_eq!(
        w.handler
            .settle(view.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    w.stop().await;
}
