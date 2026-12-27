//! The `boards.edit` and `boards.create` ApplyHandlers (BD6 task 5, ADR-0103): the six
//! obligations of the module author guide section 5 against the real handlers on the real leader
//! runtime: apply exactly once, stale proposals become conflicts, no reviewer edits, revert,
//! settle fencing, the preview, and creation applied once.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_boards::{BoardDocs as _, LateEditHandler};
use wrapt_boards_api::{AgentPolicy, BoardPatch, BoardVisibility, item_hash};
use wrapt_core::principal::PolicyMode;
use wrapt_core::refs::Ref;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, Operation, PolicyFloor,
    ProposalClass, ProposalId, ProposalState, ProposalView, RevertCall, Reverted, Settled, Target,
};

use crate::agent_actor::World;
use crate::support::user;

const MAYA: u128 = 2;
const NOOR: u128 = 3;

struct Rig {
    w: World,
    edit: Arc<dyn ApplyHandler>,
    create: Arc<dyn ApplyHandler>,
    key: String,
    board: Uuid,
}

impl Rig {
    async fn new() -> Self {
        let w = World::new().await;
        let late = LateEditHandler::new();
        late.set_deps(w.fx.deps.clone());
        let mut handlers = wrapt_boards::apply_handlers(late);
        let create = handlers.pop().unwrap();
        let edit = handlers.pop().unwrap();
        assert_eq!(edit.kind(), "boards.edit");
        assert_eq!(create.kind(), "boards.create");
        let record = w.fx.board(MAYA, "Plan").await;
        Self {
            key: record.key.clone(),
            board: record.id.as_uuid(),
            w,
            edit,
            create,
        }
    }

    /// The agent `TH-7` of NOOR, as it proposes.
    fn proposer(&self) -> Ctx {
        self.w
            .fx
            .agent_cx_as(NOOR, "TH-7", PolicyMode::Review, None)
    }

    async fn approver(&self) -> Ctx {
        self.w.fx.cx_of(MAYA).await
    }

    fn view(&self, write: &Value) -> ProposalView {
        let proposer = self.proposer();
        ProposalView {
            id: ProposalId::from_uuid(Uuid::now_v7()),
            key: "PC-1".parse().unwrap(),
            kind: "boards.edit".to_owned(),
            class: ProposalClass::EntityPatch,
            state: ProposalState::Pending,
            target: Some(Target {
                reference: self.key.parse::<Ref>().unwrap(),
                id: self.board,
            }),
            base_version: None,
            payload: json!({"ops": write, "base_version": 0, "reason": "tidy"}),
            edits: None,
            validated: None,
            applied: None,
            proposer: proposer.actor().clone(),
            created_by: proposer.actor().user_id(),
        }
    }

    async fn apply(
        &self,
        handler: &Arc<dyn ApplyHandler>,
        cx: &Ctx,
        view: &ProposalView,
        attempt: u64,
    ) -> Result<Applied, ApplyError> {
        handler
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
        self.edit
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

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(self.board)
            .fetch_one(self.w.fx.test.admin())
            .await
            .unwrap()
    }
}

fn add_write(text: &str) -> Value {
    json!({"kind": "add", "v": {"items": [
        {"id": "tmp:a", "t": "sticky", "x": 0.0, "y": 0.0, "text": text},
        {"id": "tmp:b", "t": "sticky", "x": 300.0, "y": 0.0, "text": "Second"},
        {"t": "connector", "c": {"a": {"i": "tmp:a"}, "b": {"i": "tmp:b"}}},
    ], "reason": "plan"}})
}

fn update_write(id: &str, expect: &str, text: &str) -> Value {
    json!({"kind": "update", "v": {"patches": [{"id": id, "expect": expect, "text": text}],
        "reason": "fix"}})
}

fn refused_code(error: &ApplyError) -> Option<ErrorCode> {
    match error {
        ApplyError::Refused { code, .. } => Some(*code),
        _ => None,
    }
}

// ---------------------------------------------------------------- boards.edit

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_edit_applies_exactly_once_as_the_proposer() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    let validated = r.edit.validate(&r.proposer(), &view, None).await.unwrap();
    assert_eq!(validated.fields, vec!["items".to_owned()]);
    assert!(validated.policy_floor.is_none());

    let applied = r.apply(&r.edit, &approver, &view, 1).await.unwrap();
    let edit_id = applied.inverse["agent_edit_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        applied.inverse["result"]["added"].as_array().unwrap().len(),
        3
    );
    let items = r.w.items(r.board).await;
    assert_eq!(items.len(), 3);
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    assert_eq!(
        alpha.by.as_deref(),
        Some("agent:TH-7"),
        "attributed to the proposer"
    );

    // The record: the proposer's source, the proposal, approved by a person.
    let row: (String, Option<Uuid>, Value) = sqlx::query_as(
        "SELECT source_ref, proposal_id, summary FROM boards.agent_edit WHERE id = $1::uuid",
    )
    .bind(&edit_id)
    .fetch_one(r.w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, "TH-7");
    assert_eq!(row.1, Some(view.id.as_uuid()));
    assert_eq!(row.2["human_approved"], true);
    assert_eq!(row.2["proposal_key"], "PC-1");
    // The board is stamped (the projection names the first author of the burst: the approver,
    // who is listed before the proposer's person), and the event names the proposal.
    let board = r.w.fx.service.get(&approver, &r.key).await.unwrap();
    assert_eq!(board.updated_by, user(MAYA));
    assert_eq!(board.item_count, 3);
    let events = r.w.fx.events_of("boards.board.agent_edited").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["payload"]["proposal"], "PC-1");
    assert_eq!(events[0]["payload"]["source_ref"], "TH-7");

    // A retry (a later attempt, or the same one) returns the recorded result and changes nothing.
    let again = r.apply(&r.edit, &approver, &view, 2).await.unwrap();
    assert_eq!(again, applied);
    let same = r.apply(&r.edit, &approver, &view, 1).await.unwrap();
    assert_eq!(same, applied);
    assert_eq!(r.w.items(r.board).await.len(), 3);
    assert_eq!(
        r.count("SELECT count(*) FROM boards.agent_edit WHERE board_id = $1")
            .await,
        1
    );
    assert_eq!(r.w.fx.events_of("boards.board.agent_edited").await.len(), 1);
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stale_proposal_is_a_conflict_and_nothing_is_applied() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    // An item exists; the agent proposes to change it with the hash it read.
    let seeded =
        r.w.docs
            .agent_apply(
                r.board,
                wrapt_boards::AgentCall {
                    write: serde_json::from_value(add_write("Alpha")).unwrap(),
                    tool_request: None,
                },
                &r.w.agent(),
            )
            .await
            .unwrap();
    let alpha = &seeded.outcome.added[0];
    let view = r.view(&update_write(&alpha.id, &alpha.hash, "Alpha, revised"));
    assert!(r.edit.validate(&r.proposer(), &view, None).await.is_ok());

    // A person changes the item before the reviewer approves.
    r.w.docs
        .apply_ops_as_caller(
            r.board,
            vec![wrapt_boards::ItemOp::Set {
                id: alpha.id.clone(),
                set: json!({"text": "Alpha, by a person"})
                    .as_object()
                    .unwrap()
                    .clone(),
                unset: vec![],
            }],
            &approver,
        )
        .await
        .unwrap();

    let error = r.edit.validate(&approver, &view, None).await.unwrap_err();
    let ApplyError::Stale { current } = &error else {
        panic!("stale at validate, got {error:?}");
    };
    assert_eq!(current["conflicts"][0]["id"], alpha.id.as_str());
    let error = r.apply(&r.edit, &approver, &view, 1).await.unwrap_err();
    let ApplyError::Stale { current } = &error else {
        panic!("stale at apply, got {error:?}");
    };
    assert_eq!(current["conflicts"][0]["id"], alpha.id.as_str());
    assert!(
        current["conflicts"][0]["hash"].is_string(),
        "the item's current hash is shown"
    );
    let items = r.w.items(r.board).await;
    assert_eq!(
        items
            .iter()
            .find(|i| i.id == alpha.id)
            .unwrap()
            .text
            .as_deref(),
        Some("Alpha, by a person")
    );
    assert_eq!(
        r.count(
            "SELECT count(*) FROM boards.agent_edit WHERE proposal_id IS NOT NULL AND board_id = $1"
        )
        .await,
        0,
        "no record of an unapplied proposal"
    );
    // The same proposal with the current hash applies.
    let fresh = items.iter().find(|i| i.id == alpha.id).unwrap();
    let view = r.view(&update_write(
        &alpha.id,
        &item_hash(fresh),
        "Alpha, revised",
    ));
    assert!(r.apply(&r.edit, &approver, &view, 1).await.is_ok());
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reviewers_do_not_edit_a_board_change() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    let edits = json!({"text": "changed by the reviewer"});
    let error = r
        .edit
        .validate(&approver, &view, Some(&edits))
        .await
        .unwrap_err();
    assert_eq!(refused_code(&error), Some(ErrorCode::ValidationFailed));
    let error = r
        .edit
        .apply(
            &approver,
            &ApplyCall {
                view: &view,
                edits: Some(&edits),
                attempt: Attempt(1),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(refused_code(&error), Some(ErrorCode::ValidationFailed));
    assert!(r.w.items(r.board).await.is_empty());
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_applied_proposal_is_reverted_once_and_replays() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    let applied = r.apply(&r.edit, &approver, &view, 1).await.unwrap();
    assert_eq!(r.w.items(r.board).await.len(), 3);
    let reverted = r.revert(&approver, &view, &applied, 1).await.unwrap();
    assert!(r.w.items(r.board).await.is_empty());
    let again = r.revert(&approver, &view, &applied, 2).await.unwrap();
    assert_eq!(again, reverted, "recorded result");
    // A proposal that changed nothing has nothing to undo; one with no record cannot be undone.
    let mut bare = applied.clone();
    bare.inverse = json!({});
    let other = r.view(&add_write("Other"));
    assert!(matches!(
        r.revert(&approver, &other, &bare, 1).await.unwrap_err(),
        ApplyError::Unsupported
    ));
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn settle_fences_late_attempts_and_returns_recorded_results() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    // Nothing recorded: settle fences attempts through 5.
    assert_eq!(
        r.edit
            .settle(view.id, Operation::Apply, Attempt(5))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    assert!(matches!(
        r.apply(&r.edit, &approver, &view, 3).await.unwrap_err(),
        ApplyError::Fenced
    ));
    assert!(r.w.items(r.board).await.is_empty());
    let applied = r.apply(&r.edit, &approver, &view, 6).await.unwrap();
    assert_eq!(
        r.edit
            .settle(view.id, Operation::Apply, Attempt(9))
            .await
            .unwrap(),
        Settled::Applied(applied.clone())
    );
    let reverted = r.revert(&approver, &view, &applied, 1).await.unwrap();
    assert_eq!(
        r.edit
            .settle(view.id, Operation::Revert, Attempt(9))
            .await
            .unwrap(),
        Settled::Reverted(reverted)
    );
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn validate_reports_the_policy_floor_and_hides_unreadable_boards() {
    let r = Rig::new().await;
    let maya = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    for (policy, floor) in [
        (AgentPolicy::Direct, None),
        (AgentPolicy::Review, Some(PolicyFloor::Review)),
        (AgentPolicy::ReadOnly, Some(PolicyFloor::Deny)),
    ] {
        r.w.fx
            .service
            .update(
                &maya,
                &r.key,
                BoardPatch {
                    agent_policy: Some(policy),
                    ..BoardPatch::default()
                },
                None,
            )
            .await
            .unwrap();
        let validated = r.edit.validate(&r.proposer(), &view, None).await.unwrap();
        assert_eq!(validated.policy_floor, floor, "{policy:?}");
    }
    // A caller who cannot read the board learns nothing: the proposal is stale for them.
    r.w.fx
        .service
        .update(
            &maya,
            &r.key,
            BoardPatch {
                visibility: Some(BoardVisibility::Restricted),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let outsider = r.w.fx.cx_of(4).await;
    let error = r.edit.validate(&outsider, &view, None).await.unwrap_err();
    assert!(matches!(error, ApplyError::Stale { ref current } if current == &json!({})));
    let error = r.apply(&r.edit, &outsider, &view, 1).await.unwrap_err();
    assert!(refused_code(&error).is_some(), "{error:?}");
    assert!(r.w.items(r.board).await.is_empty());
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn render_diff_shows_counts_added_text_before_after_and_a_layout_sketch() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    let DiffDoc::EntityPatch { rows } = r.edit.render_diff(&approver, &view).await.unwrap() else {
        panic!("a patch diff");
    };
    let row = |field: &str| rows.iter().find(|r| r.field == field).unwrap();
    assert_eq!(
        row("summary").after,
        json!("Adds 3 items: 1 connector, 2 sticky")
    );
    let added = row("added").after.as_array().unwrap();
    assert!(
        added
            .iter()
            .any(|v| v.as_str().unwrap().contains("\"Alpha\""))
    );
    assert!(row("layout").after.as_str().unwrap().contains('S'));

    // An update: before and after of the changed item.
    let seeded =
        r.w.docs
            .agent_apply(
                r.board,
                wrapt_boards::AgentCall {
                    write: serde_json::from_value(add_write("Alpha")).unwrap(),
                    tool_request: None,
                },
                &r.w.agent(),
            )
            .await
            .unwrap();
    let alpha = &seeded.outcome.added[0];
    let view = r.view(&update_write(&alpha.id, &alpha.hash, "Alpha, revised"));
    let DiffDoc::EntityPatch { rows } = r.edit.render_diff(&approver, &view).await.unwrap() else {
        panic!("a patch diff");
    };
    let changed = rows.iter().find(|r| r.field == "changed").unwrap();
    assert!(
        changed.before.as_array().unwrap()[0]
            .as_str()
            .unwrap()
            .contains("\"Alpha\"")
    );
    assert!(
        changed.after.as_array().unwrap()[0]
            .as_str()
            .unwrap()
            .contains("Alpha, revised")
    );
    // After a person changed it, the preview still renders (it says some items moved).
    r.w.docs
        .apply_ops_as_caller(
            r.board,
            vec![wrapt_boards::ItemOp::Set {
                id: alpha.id.clone(),
                set: json!({"text": "by a person"}).as_object().unwrap().clone(),
                unset: vec![],
            }],
            &approver,
        )
        .await
        .unwrap();
    let DiffDoc::EntityPatch { rows } = r.edit.render_diff(&approver, &view).await.unwrap() else {
        panic!("a patch diff");
    };
    assert!(rows[0].after.as_str().unwrap().contains("changed since"));
    // A caller who cannot read the board gets nothing.
    r.w.fx
        .service
        .update(
            &approver,
            &r.key,
            BoardPatch {
                visibility: Some(BoardVisibility::Restricted),
                ..BoardPatch::default()
            },
            None,
        )
        .await
        .unwrap();
    let outsider = r.w.fx.cx_of(4).await;
    assert_eq!(
        refused_code(&r.edit.render_diff(&outsider, &view).await.unwrap_err()),
        Some(ErrorCode::NotFound)
    );
    r.w.stop().await;
}

// ---------------------------------------------------------------- boards.create

fn create_view(r: &Rig, payload: Value) -> ProposalView {
    let mut view = r.view(&Value::Null);
    view.kind = "boards.create".to_owned();
    view.class = ProposalClass::EntityCreate;
    view.target = None;
    view.payload = payload;
    view
}

async fn boards(r: &Rig) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM boards.board")
        .fetch_one(r.w.fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_approved_creation_creates_the_board_once_for_the_agents_person() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let payload = json!({
        "title": "Roadmap", "description": "Q1", "template": null, "reason": "plan",
        "items": {"items": [
            {"id": "tmp:f", "t": "frame", "x": 0.0, "y": 0.0, "w": 600.0, "h": 400.0, "d": {"title": "Start"}},
            {"t": "sticky", "p": "tmp:f", "x": 20.0, "y": 20.0, "text": "First"},
        ]},
    });
    let view = create_view(&r, payload);
    assert_eq!(r.create.class(), ProposalClass::EntityCreate);
    let validated = r.create.validate(&r.proposer(), &view, None).await.unwrap();
    let acl = validated.acl.unwrap();
    assert_eq!(acl.visibility, wrapt_authz::Visibility::Restricted);
    assert_eq!(acl.acl_principals, vec![user(NOOR).as_uuid()]);
    assert!(validated.policy_floor.is_none());

    let before = boards(&r).await;
    let applied = r.apply(&r.create, &approver, &view, 1).await.unwrap();
    assert_eq!(boards(&r).await, before + 1);
    let reference = applied.created_ref.clone().unwrap();
    let id = applied.created_id.unwrap();
    // The board is NOOR's (the person the agent acts for), restricted, with its first items.
    let noor = r.w.fx.cx_of(NOOR).await;
    let record =
        r.w.fx
            .service
            .get(&noor, &reference.to_string())
            .await
            .unwrap();
    assert_eq!(record.owner_id, user(NOOR));
    assert_eq!(record.title, "Roadmap");
    assert_eq!(record.visibility, BoardVisibility::Restricted);
    assert_eq!(record.source.as_ref().unwrap()["ref"], "TH-7");
    let items = r.w.items(id).await;
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|i| i.by.as_deref() == Some("agent:TH-7")));
    assert_eq!(applied.inverse["added"].as_array().unwrap().len(), 2);
    // The reviewer does not see a restricted board that is not theirs.
    assert!(
        r.w.fx
            .service
            .get(&approver, &reference.to_string())
            .await
            .is_err()
    );

    // Applied once: a retry returns the record; settle returns it too.
    let again = r.apply(&r.create, &approver, &view, 2).await.unwrap();
    assert_eq!(again.created_id, applied.created_id);
    assert_eq!(boards(&r).await, before + 1);
    assert_eq!(r.w.items(id).await.len(), 2);
    assert_eq!(
        r.create
            .settle(view.id, Operation::Apply, Attempt(9))
            .await
            .unwrap(),
        Settled::Applied(again)
    );
    // The creation is not reverted by the handler: the owner trashes the board.
    assert!(matches!(
        r.create
            .revert(
                &approver,
                &RevertCall {
                    view: &view,
                    applied: &applied,
                    attempt: Attempt(1)
                }
            )
            .await
            .unwrap_err(),
        ApplyError::Unsupported
    ));
    r.w.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_is_fenced_validated_and_previewed() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = create_view(
        &r,
        json!({"title": "Retro", "template": "retro", "items": {"items": [
            {"t": "sticky", "x": 5000.0, "y": 0.0, "text": "Extra"}]}}),
    );
    // A fenced attempt creates nothing.
    assert_eq!(
        r.create
            .settle(view.id, Operation::Apply, Attempt(4))
            .await
            .unwrap(),
        Settled::NotApplied
    );
    let before = boards(&r).await;
    assert!(matches!(
        r.apply(&r.create, &approver, &view, 2).await.unwrap_err(),
        ApplyError::Fenced
    ));
    assert_eq!(boards(&r).await, before);
    // No reviewer edits; an unknown template is refused; a bad payload is refused.
    let edits = json!({"title": "x"});
    assert_eq!(
        refused_code(
            &r.create
                .validate(&approver, &view, Some(&edits))
                .await
                .unwrap_err()
        ),
        Some(ErrorCode::ValidationFailed)
    );
    let bad = create_view(&r, json!({"template": "no-such-template"}));
    assert!(r.create.validate(&approver, &bad, None).await.is_err());
    let worse = create_view(&r, json!({"title": 5}));
    assert_eq!(
        refused_code(
            &r.create
                .validate(&approver, &worse, None)
                .await
                .unwrap_err()
        ),
        Some(ErrorCode::ValidationFailed)
    );
    // The preview.
    let DiffDoc::EntityCreate {
        entity_kind,
        fields,
    } = r.create.render_diff(&approver, &view).await.unwrap()
    else {
        panic!("a creation diff");
    };
    assert_eq!(entity_kind, "board");
    let field = |label: &str| fields.iter().find(|f| f.label == label).unwrap();
    assert_eq!(field("Title").value, json!("Retro"));
    assert_eq!(field("Template").value, json!("retro"));
    assert!(
        field("Summary")
            .value
            .as_str()
            .unwrap()
            .starts_with("Adds 1 item")
    );
    // The template's items come with it, the proposed ones after.
    let applied = r.apply(&r.create, &approver, &view, 5).await.unwrap();
    let items = r.w.items(applied.created_id.unwrap()).await;
    assert!(items.len() > 1);
    assert!(items.iter().any(|i| i.text.as_deref() == Some("Extra")));
    r.w.stop().await;
}

fn roadmap() -> Value {
    json!({
        "title": "Roadmap", "template": null, "reason": "plan",
        "items": {"items": [
            {"t": "sticky", "x": 0.0, "y": 0.0, "text": "One"},
            {"t": "sticky", "x": 300.0, "y": 0.0, "text": "Two"},
        ]},
    })
}

/// A creation is recorded as applied only after its first items committed. A crash
/// between the board and its items leaves nothing for `settle` to report as applied, and the
/// retry finishes the same board exactly once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_creation_is_not_applied_until_its_items_commit_and_the_retry_finishes_it() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = create_view(&r, roadmap());
    let before = boards(&r).await;
    *r.w.faults.0.lock().unwrap() = wrapt_collab::CommitFault::FailBeforeCommit;
    assert!(r.apply(&r.create, &approver, &view, 1).await.is_err());
    assert_eq!(
        r.create
            .settle(view.id, Operation::Apply, Attempt(1))
            .await
            .unwrap(),
        Settled::NotApplied,
        "the items did not commit, so nothing is applied"
    );
    let applied = r.apply(&r.create, &approver, &view, 2).await.unwrap();
    assert_eq!(boards(&r).await, before + 1, "the retry finds its board");
    let id = applied.created_id.unwrap();
    assert_eq!(r.w.items(id).await.len(), 2, "the items exist exactly once");
    assert_eq!(applied.inverse["added"].as_array().unwrap().len(), 2);
    assert_eq!(
        r.create
            .settle(view.id, Operation::Apply, Attempt(9))
            .await
            .unwrap(),
        Settled::Applied(applied)
    );
    r.w.stop().await;
}

/// Concurrent attempts at one creation seed its board once, under one set of ids.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_attempts_at_a_creation_seed_the_board_once() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = create_view(&r, roadmap());
    let before = boards(&r).await;
    let (a, b, c) = tokio::join!(
        r.apply(&r.create, &approver, &view, 1),
        r.apply(&r.create, &approver, &view, 1),
        r.apply(&r.create, &approver, &view, 1),
    );
    let results: Vec<Applied> = [a, b, c].into_iter().filter_map(Result::ok).collect();
    assert!(!results.is_empty());
    assert_eq!(boards(&r).await, before + 1);
    let id = results[0].created_id.unwrap();
    assert!(results.iter().all(|x| x.created_id == Some(id)));
    assert_eq!(r.w.items(id).await.len(), 2);
    assert!(
        results
            .iter()
            .all(|x| x.inverse["added"] == results[0].inverse["added"]),
        "every attempt reports the same ids"
    );
    r.w.stop().await;
}

/// An undo of an applied proposal that finds the board changed since is a revert
/// conflict (module author guide section 5), detected before anything is changed; the
/// proposal is not marked reverted.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_handler_revert_that_finds_the_items_changed_is_a_conflict_and_changes_nothing() {
    let r = Rig::new().await;
    let approver = r.approver().await;
    let view = r.view(&add_write("Alpha"));
    let applied = r.apply(&r.edit, &approver, &view, 1).await.unwrap();
    let items = r.w.items(r.board).await;
    assert_eq!(items.len(), 3);
    // A person edits one of the added items.
    let alpha = items
        .iter()
        .find(|i| i.text.as_deref() == Some("Alpha"))
        .unwrap();
    let mut set = serde_json::Map::new();
    set.insert("text".to_owned(), json!("Alpha, reworded"));
    r.w.docs
        .apply_ops(
            r.board,
            vec![wrapt_boards::ItemOp::Set {
                id: alpha.id.clone(),
                set,
                unset: Vec::new(),
            }],
            approver.actor(),
        )
        .await
        .unwrap();
    let before = r.w.items(r.board).await;
    let error = r.revert(&approver, &view, &applied, 1).await.unwrap_err();
    assert!(
        matches!(error, ApplyError::Conflict { .. }),
        "a conflict, got {error:?}"
    );
    assert_eq!(r.w.items(r.board).await, before, "nothing was changed");
    assert_eq!(
        r.edit
            .settle(view.id, Operation::Revert, Attempt(5))
            .await
            .unwrap(),
        Settled::NotApplied,
        "the revert is not recorded"
    );
    r.w.stop().await;
}
