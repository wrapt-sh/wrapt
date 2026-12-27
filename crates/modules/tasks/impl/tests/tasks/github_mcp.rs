//! `tasks.link` with `kind: pull_request` and `tasks.get` `code_links` (plan D11): the direct
//! path, the review path through C8, and the GitHub read that precedes every transaction.
use crate::support::{github::G, member};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput, ToolSpec};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, GateOutcome, ProposalClass, ProposalDraft,
    ProposalId, ProposalState, ProposalView, RevertCall, Target,
};
use wrapt_tasks_api::{Task, TasksError};

const REPO: &str = "acme-example/app";
const URL: &str = "https://github.com/acme-example/app/pull/418";

struct NoViews;
#[async_trait::async_trait]
impl wrapt_shell_api::SavedViewReader for NoViews {
    async fn read(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
    ) -> Result<Option<wrapt_shell_api::SavedView>, wrapt_shell_api::ShellError> {
        Ok(None)
    }
}

/// A proposal gate that keeps the drafts it is given and proposes every one of them.
#[derive(Default)]
struct Recorder(Mutex<Vec<ProposalDraft>>);
#[async_trait::async_trait]
impl wrapt_shell_api::ProposalService for Recorder {
    async fn submit(
        &self,
        _: &Ctx,
        _: ProposalDraft,
    ) -> Result<wrapt_shell_api::Submitted, wrapt_shell_api::ShellError> {
        Err(wrapt_shell_api::ShellError::NotFound)
    }
    async fn get(
        &self,
        _: &Ctx,
        _: &wrapt_core::refs::HumanKey,
    ) -> Result<wrapt_shell_api::Proposal, wrapt_shell_api::ShellError> {
        Err(wrapt_shell_api::ShellError::NotFound)
    }
    async fn gate(
        &self,
        _: &Ctx,
        draft: ProposalDraft,
    ) -> Result<GateOutcome, wrapt_shell_api::ShellError> {
        let mut drafts = self.0.lock().unwrap();
        drafts.push(draft);
        Ok(GateOutcome::Proposed(
            format!("PC-{}", drafts.len()).parse().unwrap(),
        ))
    }
}

struct World {
    g: G,
    tools: Vec<ToolSpec>,
    gate: Arc<Recorder>,
}

async fn world() -> World {
    let g = G::new().await;
    let recorder = Arc::new(Recorder::default());
    let gate = wrapt_tasks::LateTaskGate::new();
    gate.set(recorder.clone());
    let late = wrapt_tasks::LateTools::with_gate(gate);
    late.set(g.fx.deps.clone(), Arc::new(NoViews));
    World {
        tools: wrapt_tasks::mcp_tools(late),
        gate: recorder,
        g,
    }
}

fn open_pr(number: u64) -> Value {
    let mut item = G::item("pr_opened", &[], &json!({"title": "Add widget"}));
    item["number"] = json!(number);
    item
}

impl World {
    async fn call(&self, cx: &Ctx, name: &str, args: Value) -> Result<ToolOutput, ToolError> {
        (self
            .tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap()
            .handler)(ToolCall {
            cx: cx.clone(),
            args,
        })
        .await
    }

    async fn task(&self, title: &str) -> Task {
        self.g.task(title).await
    }

    async fn version(&self, key: &str) -> i64 {
        i64::from(
            self.g
                .fx
                .service
                .get(&self.g.fx.cx(member(1)), key)
                .await
                .unwrap()
                .version,
        )
    }

    async fn link(
        &self,
        cx: &Ctx,
        task: &Task,
        op: &str,
        extra: Value,
        key: &str,
    ) -> Result<ToolOutput, ToolError> {
        let mut args = json!({
            "key": task.key, "op": op, "kind": "pull_request", "target": URL,
            "expected_version": self.version(&task.key).await, "idempotency_key": key,
        });
        for (k, v) in extra.as_object().cloned().unwrap_or_default() {
            args[k] = v;
        }
        self.call(cx, "tasks.link", args).await
    }

    async fn requests(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM tasks.tool_request")
            .fetch_one(self.g.fx.test.admin())
            .await
            .unwrap()
    }

    fn drafts(&self) -> Vec<ProposalDraft> {
        std::mem::take(&mut *self.gate.0.lock().unwrap())
    }
}

#[tokio::test]
async fn adding_an_open_pull_request_links_it_and_moves_the_task_to_in_review() {
    let w = world().await;
    let t = w.task("Add widget").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let cx = w.g.fx.cx(member(1));
    let out = w.link(&cx, &t, "add", json!({}), "k1").await.unwrap();
    assert_eq!(out.outcome, Outcome::Applied);
    assert_eq!(out.value["status"], "applied");
    assert_eq!(out.value["ref"], json!(t.key));
    let link = w.g.only_link(&t).await;
    assert_eq!((link.kind.as_str(), link.number), ("pr", Some(418)));
    assert_eq!(link.state, "open");
    assert!(link.closing && link.explicit);
    assert_eq!(link.source, "api");
    assert_eq!(w.g.status(&t.key).await, "in_review");
    assert_eq!(out.value["version"], json!(w.version(&t.key).await));
    assert_eq!(w.g.fx.github.calls(), [(REPO.to_owned(), 418)]);
}

#[tokio::test]
async fn closing_false_links_a_related_pull_request() {
    let w = world().await;
    let t = w.task("Related").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    w.link(
        &w.g.fx.cx(member(1)),
        &t,
        "add",
        json!({"closing": false}),
        "k1",
    )
    .await
    .unwrap();
    assert!(!w.g.only_link(&t).await.closing);
}

#[tokio::test]
async fn removing_unlinks_the_matching_pull_request_and_a_missing_one_is_not_found() {
    let w = world().await;
    let t = w.task("Remove").await;
    let cx = w.g.fx.cx(member(1));
    // Nothing is linked yet.
    let err = w
        .link(&cx, &t, "remove", json!({}), "none")
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::NotFound);
    w.g.fx.github.set(REPO, 418, open_pr(418));
    w.link(&cx, &t, "add", json!({}), "add").await.unwrap();
    let before = w.g.fx.github.calls().len();
    let out = w.link(&cx, &t, "remove", json!({}), "rm").await.unwrap();
    assert_eq!(out.value["status"], "applied");
    // Removing never reads GitHub.
    assert_eq!(w.g.fx.github.calls().len(), before);
    assert_eq!(w.g.only_link(&t).await.removed.as_deref(), Some("unlinked"));
    // The status stays where the link-time rule put it.
    assert_eq!(w.g.status(&t.key).await, "in_review");
    let again = w
        .link(&cx, &t, "remove", json!({}), "rm2")
        .await
        .unwrap_err();
    assert_eq!(again.code, ErrorCode::NotFound);
}

#[tokio::test]
async fn a_bad_url_is_a_validation_error_and_reads_nothing() {
    let w = world().await;
    let t = w.task("Bad URL").await;
    let cx = w.g.fx.cx(member(1));
    for target in [
        "https://github.com/acme-example/app/issues/4",
        "https://gitlab.example/acme-example/app/pull/4",
        "not a url",
    ] {
        let err = w
            .link(&cx, &t, "add", json!({"target": target}), "bad")
            .await
            .unwrap_err();
        assert_eq!(err.code, TasksError::InvalidUrl.error_code(), "{target}");
    }
    assert!(w.g.fx.github.calls().is_empty());
    assert_eq!(w.requests().await, 0);
}

#[tokio::test]
async fn a_pull_request_the_app_cannot_see_changes_and_records_nothing() {
    let w = world().await;
    let t = w.task("Hidden").await;
    let err = w
        .link(&w.g.fx.cx(member(1)), &t, "add", json!({}), "k1")
        .await
        .unwrap_err();
    assert_eq!(err.code, TasksError::PullRequestNotFound.error_code());
    assert!(w.g.links(&t).await.is_empty());
    assert_eq!(w.requests().await, 0);
}

#[tokio::test]
async fn an_unavailable_provider_is_retryable_and_the_same_key_works_afterwards() {
    let w = world().await;
    let t = w.task("Offline").await;
    let cx = w.g.fx.cx(member(1));
    w.g.fx.github.set(REPO, 418, open_pr(418));
    w.g.fx.github.unavailable();
    let err = w.link(&cx, &t, "add", json!({}), "same").await.unwrap_err();
    assert_eq!(err.code, TasksError::ProviderUnavailable.error_code());
    assert!(w.g.links(&t).await.is_empty());
    assert_eq!(w.requests().await, 0, "no ledger row for a failed read");
    w.g.fx.github.available();
    w.link(&cx, &t, "add", json!({}), "same").await.unwrap();
    assert_eq!(w.g.only_link(&t).await.state, "open");
}

#[tokio::test]
async fn a_replay_returns_the_stored_result_without_reading_github_again() {
    let w = world().await;
    let t = w.task("Replay").await;
    let cx = w.g.fx.cx(member(1));
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let args = json!({
        "key": t.key, "op": "add", "kind": "pull_request", "target": URL,
        "expected_version": w.version(&t.key).await, "idempotency_key": "replay",
    });
    let first = w.call(&cx, "tasks.link", args.clone()).await.unwrap();
    let again = w.call(&cx, "tasks.link", args.clone()).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(w.g.fx.github.calls().len(), 1);
    assert_eq!(w.g.links(&t).await.len(), 1);
    let mut other = args;
    other["closing"] = json!(false);
    let err = w.call(&cx, "tasks.link", other).await.unwrap_err();
    assert_eq!(err.code, ErrorCode::IdempotencyKeyReused);
}

#[tokio::test]
async fn a_stale_expected_version_conflicts_and_links_nothing() {
    let w = world().await;
    let t = w.task("Stale").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let args = json!({
        "key": t.key, "op": "add", "kind": "pull_request", "target": URL,
        "expected_version": w.version(&t.key).await + 5, "idempotency_key": "stale",
    });
    let err = w
        .call(&w.g.fx.cx(member(1)), "tasks.link", args)
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::VersionConflict);
    assert!(w.g.links(&t).await.is_empty());
    assert_eq!(w.requests().await, 0);
}

#[tokio::test]
async fn closing_is_only_for_pull_requests() {
    let w = world().await;
    let t = w.task("Closing").await;
    let other = w.task("Other").await;
    let err = w
        .call(
            &w.g.fx.cx(member(1)),
            "tasks.link",
            json!({"key": t.key, "op": "add", "kind": "relates_to", "target": other.key,
                   "closing": true, "expected_version": 1, "idempotency_key": "k"}),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::ValidationFailed);
}

// ---- the review path (C8) ----

fn handler(w: &World) -> Arc<dyn ApplyHandler> {
    let late = wrapt_tasks::LateTasks::new();
    late.set(w.g.fx.deps.clone());
    wrapt_tasks::apply_handlers(late)
        .into_iter()
        .find(|h| h.kind() == "tasks.link")
        .unwrap()
}

fn view(task: &Task, proposer: &Ctx, draft: &ProposalDraft) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: "tasks.link".into(),
        class: ProposalClass::EntityPatch,
        state: ProposalState::Pending,
        target: Some(Target {
            reference: task.key.parse().unwrap(),
            id: task.id.as_uuid(),
        }),
        base_version: draft.payload["base_version"]
            .as_i64()
            .and_then(|n| wrapt_core::Version::try_from(n).ok()),
        payload: draft.payload.clone(),
        edits: None,
        validated: None,
        applied: None,
        proposer: proposer.actor().clone(),
        created_by: proposer.actor().user_id(),
    }
}

async fn apply(
    h: &dyn ApplyHandler,
    cx: &Ctx,
    v: &ProposalView,
    n: u64,
) -> Result<wrapt_shell_api::Applied, ApplyError> {
    h.apply(
        cx,
        &ApplyCall {
            view: v,
            edits: v.edits.as_ref(),
            attempt: Attempt(n),
        },
    )
    .await
}

#[tokio::test]
async fn a_review_policy_proposal_carries_the_snapshot_and_applies_through_c8() {
    let w = world().await;
    let t = w.task("Review").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    let out = w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    assert_eq!(out.value["status"], "proposed");
    // Proposed, not written; GitHub was read once, at proposal time.
    assert!(w.g.links(&t).await.is_empty());
    assert_eq!(w.g.fx.github.calls().len(), 1);
    let mut drafts = w.drafts();
    assert_eq!(drafts.len(), 1);
    let draft = drafts.remove(0);
    assert_eq!(draft.kind, "tasks.link");
    assert_eq!(draft.payload["kind"], "pull_request");
    assert_eq!(draft.payload["op"], "add");
    assert_eq!(draft.payload["target"], URL);
    assert!(draft.payload["closing"].is_null());
    assert_eq!(draft.payload["pull_request"]["number"], 418);
    assert_eq!(
        draft.payload["pull_request"]["repository"]["full_name"],
        REPO
    );

    // The reviewer sees repo#number and the title.
    let h = handler(&w);
    let reviewer = w.g.fx.cx(member(1));
    let v = view(&t, &agent, &draft);
    let diff = serde_json::to_string(&h.render_diff(&reviewer, &v).await.unwrap()).unwrap();
    assert!(diff.contains("acme-example/app#418"), "{diff}");
    assert!(diff.contains("Add widget"), "{diff}");

    // Approval writes from a fresh read of GitHub, never from the payload's snapshot.
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    assert_eq!(w.g.fx.github.calls().len(), 2);
    let link = w.g.only_link(&t).await;
    assert_eq!((link.number, link.state.as_str()), (Some(418), "open"));
    assert!(link.closing && link.explicit);
    assert_eq!(w.g.status(&t.key).await, "in_review");
    assert_eq!(done.version.map(i64::from), Some(w.version(&t.key).await));

    // Reverting an add unlinks.
    h.revert(
        &reviewer,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(w.g.only_link(&t).await.removed.as_deref(), Some("unlinked"));
}

#[tokio::test]
async fn a_forged_snapshot_in_a_proposal_never_becomes_provider_state() {
    let w = world().await;
    let t = w.task("Forged").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    let mut draft = w.drafts().remove(0);
    // The generic proposal path accepts any payload: claim a merged pull request from 2099.
    draft.payload["pull_request"]["state"] = json!("closed");
    draft.payload["pull_request"]["merged"] = json!(true);
    draft.payload["pull_request"]["merged_at"] = json!("2099-01-01T00:00:00Z");
    draft.payload["pull_request"]["updated_at"] = json!("2099-01-01T00:00:00Z");
    let reviewer = w.g.fx.cx(member(1));
    let v = view(&t, &agent, &draft);
    let h = handler(&w);
    // The diff shows the URL's repo#number and no provider state from the payload.
    let diff = serde_json::to_string(&h.render_diff(&reviewer, &v).await.unwrap()).unwrap();
    assert!(diff.contains("acme-example/app#418"), "{diff}");
    assert!(
        !diff.contains("merged") && !diff.contains("closed"),
        "{diff}"
    );
    apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    // Approval read GitHub again and wrote what it said.
    assert_eq!(w.g.fx.github.calls().len(), 2);
    assert_eq!(w.g.only_link(&t).await.state, "open");
    assert_eq!(w.g.status(&t.key).await, "in_review");
    // The watermark is the real one: a genuine later delivery still applies.
    let mut merged = G::item("pr_merged", &[&t.key], &json!({}));
    merged["number"] = json!(418);
    merged["updated_at"] = json!("2026-10-27T11:00:00Z");
    w.g.emit(&merged).await;
    w.g.drain().await;
    assert_eq!(w.g.only_link(&t).await.state, "merged");
}

#[tokio::test]
async fn approval_refuses_a_pull_request_github_no_longer_has_and_retries_when_it_is_down() {
    let w = world().await;
    let t = w.task("Gone").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    let draft = w.drafts().remove(0);
    let reviewer = w.g.fx.cx(member(1));
    let v = view(&t, &agent, &draft);
    let h = handler(&w);
    w.g.fx.github.unavailable();
    let down = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap_err();
    assert!(
        matches!(down, ApplyError::Unknown(_)) && !down.is_certain(),
        "{down:?}"
    );
    assert!(w.g.links(&t).await.is_empty());
    w.g.fx.github.available();
    // The retry is a later attempt of the same operation and now succeeds.
    apply(h.as_ref(), &reviewer, &v, 2).await.unwrap();
    assert_eq!(w.g.only_link(&t).await.state, "open");
    // A second approval attempt replays the stored result, even with GitHub down.
    w.g.fx.github.unavailable();
    let calls = w.g.fx.github.calls().len();
    apply(h.as_ref(), &reviewer, &v, 3).await.unwrap();
    assert_eq!(w.g.fx.github.calls().len(), calls);
    w.g.fx.github.available();
    // A pull request GitHub does not have is a certain refusal.
    let mut missing = draft.clone();
    missing.payload["target"] = json!("https://github.com/acme-example/app/pull/9");
    missing.payload["pull_request"]["number"] = json!(9);
    let t2 = w.task("Gone 2").await;
    missing.payload["base_version"] = json!(w.version(&t2.key).await);
    let v2 = view(&t2, &agent, &missing);
    let err = apply(h.as_ref(), &reviewer, &v2, 1).await.unwrap_err();
    assert!(
        matches!(&err, ApplyError::Refused { code, .. } if *code == TasksError::PullRequestNotFound.error_code()),
        "{err:?}"
    );
    assert!(w.g.links(&t2).await.is_empty());
}

#[tokio::test]
async fn pull_request_proposals_validate_against_the_live_code_links() {
    let w = world().await;
    let t = w.task("Guarded").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    let draft = w.drafts().remove(0);
    let reviewer = w.g.fx.cx(member(1));
    let h = handler(&w);
    let v = view(&t, &agent, &draft);
    // No code links yet: the changed field is empty, so an `only_empty_fields` guard passes.
    let empty = h.validate(&reviewer, &v, None).await.unwrap();
    assert_eq!(empty.fields, ["code_links"]);
    assert_eq!(empty.current["code_links"], json!([]));
    // With a live code link (and no graph links) it is not empty.
    w.link(&reviewer, &t, "add", json!({}), "own")
        .await
        .unwrap();
    let mut v = view(&t, &agent, &draft);
    v.base_version = wrapt_core::Version::try_from(w.version(&t.key).await).ok();
    let full = h.validate(&reviewer, &v, None).await.unwrap();
    assert_eq!(full.fields, ["code_links"]);
    assert_eq!(full.current["code_links"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn applying_from_the_snapshot_keeps_newer_stored_state() {
    let w = world().await;
    let t = w.task("Watermark").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    let mut draft = w.drafts().remove(0);
    // Meanwhile a newer delivery says the pull request was merged.
    let mut merged = G::item("pr_merged", &[&t.key], &json!({}));
    merged["number"] = json!(418);
    merged["updated_at"] = json!("2026-10-27T11:00:00Z");
    w.g.emit(&merged).await;
    w.g.drain().await;
    let before = w.g.links(&t).await;
    // The reviewer rebased the proposal onto the task as it is now.
    draft.payload["base_version"] = json!(w.version(&t.key).await);
    let reviewer = w.g.fx.cx(member(1));
    let v = view(&t, &agent, &draft);
    let h = handler(&w);
    apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    let links = w.g.links(&t).await;
    assert_eq!(links.len(), 1, "{before:?} {links:?}");
    assert_eq!(
        links[0].state, "merged",
        "the snapshot must not roll the state back"
    );
}

async fn revert(
    h: &dyn ApplyHandler,
    cx: &Ctx,
    v: &ProposalView,
    done: &wrapt_shell_api::Applied,
    n: u64,
) -> Result<wrapt_shell_api::Reverted, ApplyError> {
    h.revert(
        cx,
        &RevertCall {
            view: v,
            applied: done,
            attempt: Attempt(n),
        },
    )
    .await
}

#[tokio::test]
async fn undo_does_not_remove_a_later_human_relink_of_the_same_pull_request() {
    let w = world().await;
    let t = w.task("Relinked").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, &t, "add", json!({}), "p1").await.unwrap();
    let draft = w.drafts().remove(0);
    let reviewer = w.g.fx.cx(member(1));
    let v = view(&t, &agent, &draft);
    let h = handler(&w);
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    // A person unlinks it and links it again: the same row comes back to life.
    let id = w.g.fx.service.code_links(&reviewer, &t.key).await.unwrap()[0].id;
    w.g.fx
        .service
        .unlink_code(&reviewer, &t.key, id, None)
        .await
        .unwrap();
    w.g.fx
        .service
        .link_pull_request(
            &reviewer,
            &t.key,
            wrapt_tasks_api::LinkPullRequest {
                repository: REPO.into(),
                number: 418,
                closing: Some(false),
                source: wrapt_tasks_api::LinkOrigin::Api,
            },
            None,
        )
        .await
        .unwrap();
    let err = revert(h.as_ref(), &reviewer, &v, &done, 2)
        .await
        .unwrap_err();
    assert!(matches!(err, ApplyError::Conflict { .. }), "{err:?}");
    let link = w.g.only_link(&t).await;
    assert!(link.removed.is_none() && !link.closing, "{link:?}");
}

/// A detected, related-only link of `t` to #418, and a proposal to add it as closing.
async fn detected_related_link(w: &World, t: &Task) -> (ProposalView, Ctx) {
    w.g.fx.github.set(REPO, 418, open_pr(418));
    w.g.send("pr_opened", &[&t.key], json!({"number": 418}))
        .await;
    sqlx::query("UPDATE tasks.code_link SET closing=false WHERE task_id=$1")
        .bind(t.id.as_uuid())
        .execute(w.g.fx.test.admin())
        .await
        .unwrap();
    let before = w.g.only_link(t).await;
    assert!(!before.closing && !before.explicit, "{before:?}");
    let agent = w.g.fx.agent_cx(false);
    w.link(&agent, t, "add", json!({"closing": true}), "p1")
        .await
        .unwrap();
    let draft = w.drafts().remove(0);
    (view(t, &agent, &draft), w.g.fx.cx(member(1)))
}

#[tokio::test]
async fn undo_restores_what_an_add_changed_on_an_existing_link() {
    let w = world().await;
    let t = w.task("Existing").await;
    let (v, reviewer) = detected_related_link(&w, &t).await;
    let before = w.g.only_link(&t).await;
    let h = handler(&w);
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    let after = w.g.only_link(&t).await;
    assert!(
        after.closing && after.explicit && after.source == "api",
        "{after:?}"
    );
    revert(h.as_ref(), &reviewer, &v, &done, 2).await.unwrap();
    assert_eq!(w.g.only_link(&t).await, before);
}

#[tokio::test]
async fn undo_conflicts_when_the_link_was_changed_after_the_add() {
    let w = world().await;
    let t = w.task("Changed").await;
    let (v, reviewer) = detected_related_link(&w, &t).await;
    let h = handler(&w);
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    // A person made it related-only again.
    sqlx::query("UPDATE tasks.code_link SET closing=false WHERE task_id=$1")
        .bind(t.id.as_uuid())
        .execute(w.g.fx.test.admin())
        .await
        .unwrap();
    let err = revert(h.as_ref(), &reviewer, &v, &done, 2)
        .await
        .unwrap_err();
    assert!(matches!(err, ApplyError::Conflict { .. }), "{err:?}");
    let link = w.g.only_link(&t).await;
    assert!(link.removed.is_none() && link.explicit, "{link:?}");
}

#[tokio::test]
async fn undo_of_an_add_that_revived_a_detected_tombstone_restores_the_tombstone() {
    let w = world().await;
    let t = w.task("Revived").await;
    let (v, reviewer) = detected_related_link(&w, &t).await;
    // The key left the description: a tombstone with its own reason.
    sqlx::query("UPDATE tasks.code_link SET removed_at=now(), removed_reason='key_removed', generation=generation+1 WHERE task_id=$1")
        .bind(t.id.as_uuid())
        .execute(w.g.fx.test.admin())
        .await
        .unwrap();
    let before = w.g.only_link(&t).await;
    let h = handler(&w);
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    assert!(w.g.only_link(&t).await.removed.is_none());
    revert(h.as_ref(), &reviewer, &v, &done, 2).await.unwrap();
    assert_eq!(w.g.only_link(&t).await, before);
}

#[tokio::test]
async fn reverting_a_remove_links_the_pull_request_again_as_explicit() {
    let w = world().await;
    let t = w.task("Undo remove").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    let member_cx = w.g.fx.cx(member(1));
    w.link(&member_cx, &t, "add", json!({"closing": false}), "a")
        .await
        .unwrap();
    let agent = w.g.fx.agent_cx(false);
    let out = w.link(&agent, &t, "remove", json!({}), "p2").await.unwrap();
    assert_eq!(out.outcome, Outcome::Proposed);
    let draft = w.drafts().remove(0);
    assert!(draft.payload.get("pull_request").is_none() || draft.payload["pull_request"].is_null());
    let calls = w.g.fx.github.calls().len();
    let h = handler(&w);
    let v = view(&t, &agent, &draft);
    let done = apply(h.as_ref(), &member_cx, &v, 1).await.unwrap();
    assert_eq!(w.g.only_link(&t).await.removed.as_deref(), Some("unlinked"));
    h.revert(
        &member_cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let link = w.g.only_link(&t).await;
    assert!(link.removed.is_none() && link.explicit);
    assert!(!link.closing, "the earlier closing choice comes back");
    assert_eq!(
        w.g.fx.github.calls().len(),
        calls,
        "a revert never reads GitHub"
    );
}

#[tokio::test]
async fn a_failed_github_read_leaves_no_proposal_and_no_ledger_row() {
    let w = world().await;
    let t = w.task("Gate offline").await;
    w.g.fx.github.set(REPO, 418, open_pr(418));
    w.g.fx.github.unavailable();
    let agent = w.g.fx.agent_cx(false);
    let err = w
        .link(&agent, &t, "add", json!({}), "p1")
        .await
        .unwrap_err();
    assert_eq!(err.code, TasksError::ProviderUnavailable.error_code());
    assert!(w.drafts().is_empty());
    assert_eq!(w.requests().await, 0);
    w.g.fx.github.available();
    let missing = w
        .link(
            &agent,
            &t,
            "add",
            json!({"target": "https://github.com/acme-example/app/pull/9"}),
            "p2",
        )
        .await
        .unwrap_err();
    assert_eq!(missing.code, TasksError::PullRequestNotFound.error_code());
    assert!(w.drafts().is_empty());
}

// ---- tasks.get ----

#[tokio::test]
async fn tasks_get_returns_the_newest_twenty_live_links_in_compact_rows() {
    let w = world().await;
    w.g.set_people(json!({"people": {"maya-example": "@user2"}}))
        .await;
    let t = w.task("Many").await;
    let cx = w.g.fx.cx(member(1));
    let mut first = None;
    for number in 1..=22u64 {
        w.g.fx.github.set(REPO, number, open_pr(number));
        let link =
            w.g.fx
                .service
                .link_pull_request(
                    &cx,
                    &t.key,
                    wrapt_tasks_api::LinkPullRequest {
                        repository: REPO.into(),
                        number,
                        closing: None,
                        source: wrapt_tasks_api::LinkOrigin::Api,
                    },
                    None,
                )
                .await
                .unwrap();
        first.get_or_insert(link.id);
    }
    let out = w
        .call(&cx, "tasks.get", json!({"key": t.key}))
        .await
        .unwrap();
    let rows = out.value["code_links"].as_array().unwrap();
    assert_eq!(rows.len(), 20);
    let numbers: Vec<i64> = rows.iter().map(|r| r["number"].as_i64().unwrap()).collect();
    assert_eq!(numbers, (3..=22).rev().collect::<Vec<i64>>());
    let row = &rows[0];
    assert_eq!(row["kind"], "pr");
    assert_eq!(row["repo"], REPO);
    assert_eq!(row["title"], "Add widget");
    assert_eq!(row["state"], "open");
    assert_eq!(row["closing"], true);
    assert!(row["url"].as_str().unwrap().ends_with("/pull/418"));
    assert_eq!(row["author"]["login"], "maya-example");
    assert_eq!(row["author"]["name"], "Fictional person");
    assert!(
        row.get("id").is_none(),
        "raw ids stay out of the compact row"
    );
    assert!(serde_json::to_string(&out.value).unwrap().chars().count() <= 24_000);

    // A removed link is absent and the oldest live ones move up.
    let all = w.g.fx.service.code_links(&cx, &t.key).await.unwrap();
    let newest = all.iter().find(|l| l.number == Some(22)).unwrap().id;
    w.g.fx
        .service
        .unlink_code(&cx, &t.key, newest, None)
        .await
        .unwrap();
    let out = w
        .call(&cx, "tasks.get", json!({"key": t.key}))
        .await
        .unwrap();
    let numbers: Vec<i64> = out.value["code_links"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["number"].as_i64().unwrap())
        .collect();
    assert_eq!(numbers, (2..=21).rev().collect::<Vec<i64>>());
}

#[tokio::test]
async fn tasks_get_without_links_has_an_empty_list() {
    let w = world().await;
    let t = w.task("Bare").await;
    let out = w
        .call(&w.g.fx.cx(member(1)), "tasks.get", json!({"key": t.key}))
        .await
        .unwrap();
    assert_eq!(out.value["code_links"], json!([]));
}
