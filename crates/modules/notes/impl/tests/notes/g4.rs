//! MCP2 G4: proposal obligations, actual attachment inverses and request retention.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support::{ADMIN, Fx, GUEST};
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_core::principal::PolicyMode;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_notes::{LateEditHandler, write_handlers};
use wrapt_notes_api::{AttachNote, NotePatch};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, Operation, ProposalClass, ProposalId,
    ProposalState, ProposalView, RevertCall, Settled, Target,
};

async fn fixture(kind: &str) -> (Fx, Arc<dyn ApplyHandler>, ProposalView) {
    let fx = Fx::new().await;
    let space = fx.workspace("Fictional knowledge").await;
    let page = fx.note(ADMIN, &space, "Fictional page").await;
    let other = fx.note(ADMIN, &space, "Fictional target").await;
    let proposer = fx.agent_cx_as(2, "TH-7", PolicyMode::Review, None);
    let late = LateEditHandler::new();
    late.set_deps(fx.deps.clone());
    let handler = write_handlers(late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap();
    let create = kind == "notes.create";
    let view = ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: if create {
            ProposalClass::EntityCreate
        } else {
            ProposalClass::EntityPatch
        },
        state: ProposalState::Pending,
        target: (!create).then(|| Target {
            id: page.id.as_uuid(),
            reference: page.key.parse().unwrap(),
        }),
        base_version: None,
        payload: if create {
            json!({"space_id":space.id,"title":"Agent page","markdown":"Initial body","attach_to":[]})
        } else {
            json!({"op":"attach","target":other.key})
        },
        edits: None,
        validated: None,
        applied: None,
        proposer: proposer.actor().clone(),
        created_by: proposer.actor().user_id(),
    };
    (fx, handler, view)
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
            edits: None,
            attempt: Attempt(n),
        },
    )
    .await
}
async fn obligation(kind: &str, number: u8) {
    let (fx, h, mut v) = fixture(kind).await;
    let cx = fx.cx_of(ADMIN).await;
    match number {
        1 => {
            assert_eq!(
                h.settle(v.id, Operation::Apply, Attempt(2)).await.unwrap(),
                Settled::NotApplied
            );
            assert_eq!(
                apply(h.as_ref(), &cx, &v, 2).await.unwrap_err(),
                ApplyError::Fenced
            );
            let a = apply(h.as_ref(), &cx, &v, 3).await.unwrap();
            assert_eq!(
                apply(h.as_ref(), &fx.cx_of(GUEST).await, &v, 1)
                    .await
                    .unwrap(),
                a
            );
            assert_eq!(
                h.settle(v.id, Operation::Apply, Attempt(9)).await.unwrap(),
                Settled::Applied(a.clone())
            );
            assert_eq!(
                h.settle(v.id, Operation::Revert, Attempt(4)).await.unwrap(),
                Settled::NotApplied
            );
            assert_eq!(
                h.revert(
                    &cx,
                    &RevertCall {
                        view: &v,
                        applied: &a,
                        attempt: Attempt(4)
                    }
                )
                .await
                .unwrap_err(),
                ApplyError::Fenced
            );
            let r = h
                .revert(
                    &cx,
                    &RevertCall {
                        view: &v,
                        applied: &a,
                        attempt: Attempt(5),
                    },
                )
                .await
                .unwrap();
            assert_eq!(
                h.revert(
                    &fx.cx_of(GUEST).await,
                    &RevertCall {
                        view: &v,
                        applied: &a,
                        attempt: Attempt(1)
                    }
                )
                .await
                .unwrap(),
                r
            );
        }
        2 => {
            let original = v.payload.clone();
            v.payload["title"] = json!("");
            if kind == "notes.attach" {
                v.payload["target"] = json!("N-999999");
            }
            assert!(matches!(
                apply(h.as_ref(), &cx, &v, 1).await,
                Err(ApplyError::Refused { .. } | ApplyError::Stale { .. })
            ));
            assert_eq!(
                h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
                Settled::NotApplied
            );
            // Like the Tasks obligation test, reject the agent stamp only at COMMIT.
            sqlx::raw_sql("CREATE TABLE notes.fictional_handler_actor (actor jsonb PRIMARY KEY); INSERT INTO notes.fictional_handler_actor SELECT DISTINCT updated_via FROM notes.note; ALTER TABLE notes.note ADD CONSTRAINT fictional_commit_failure FOREIGN KEY (updated_via) REFERENCES notes.fictional_handler_actor(actor) DEFERRABLE INITIALLY DEFERRED")
                .execute(fx.test.admin()).await.unwrap();
            v.id = ProposalId::new();
            v.payload = original;
            assert!(matches!(
                apply(h.as_ref(), &cx, &v, 1).await,
                Err(ApplyError::Unknown(_))
            ));
            assert_eq!(
                h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
                Settled::NotApplied
            );
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note")
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
            assert_eq!(count, 2);
            if kind == "notes.attach" {
                assert!(
                    fx.service
                        .get(&cx, &v.target.as_ref().unwrap().reference.to_string())
                        .await
                        .unwrap()
                        .attached
                        .is_empty()
                );
            }
        }
        3 => {
            assert!(matches!(
                apply(h.as_ref(), &fx.cx_of(GUEST).await, &v, 1).await,
                Err(ApplyError::Refused {
                    code: ErrorCode::Forbidden | ErrorCode::NotFound,
                    ..
                })
            ));
            let a = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
            assert!(matches!(
                h.revert(
                    &fx.cx_of(GUEST).await,
                    &RevertCall {
                        view: &v,
                        applied: &a,
                        attempt: Attempt(1)
                    }
                )
                .await,
                Err(ApplyError::Refused { .. })
            ));
        }
        4 => {
            let a = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
            if kind == "notes.create" {
                let key = a.created_ref.as_ref().unwrap().to_string();
                let page = fx.service.get(&cx, &key).await.unwrap();
                fx.service
                    .update(
                        &cx,
                        &key,
                        NotePatch {
                            title: Some("Human revision".into()),
                            ..NotePatch::default()
                        },
                        Some(page.version),
                    )
                    .await
                    .unwrap();
            } else {
                fx.service
                    .detach(
                        &cx,
                        &v.target.as_ref().unwrap().reference.to_string(),
                        AttachNote {
                            target: v.payload["target"].as_str().unwrap().into(),
                        },
                    )
                    .await
                    .unwrap();
            }
            assert!(matches!(
                h.revert(
                    &cx,
                    &RevertCall {
                        view: &v,
                        applied: &a,
                        attempt: Attempt(1)
                    }
                )
                .await,
                Err(ApplyError::Conflict { .. })
            ));
        }
        5 => {
            v.target = None;
            v.payload = Value::Null;
            fx.gate(false).await;
            assert_eq!(
                h.settle(v.id, Operation::Apply, Attempt(11)).await.unwrap(),
                Settled::NotApplied
            );
            assert_eq!(
                h.settle(v.id, Operation::Revert, Attempt(11))
                    .await
                    .unwrap(),
                Settled::NotApplied
            );
        }
        6 => {
            let space = fx.restricted(2, "Fictional private").await;
            let page = fx.note(2, &space, "Hidden page").await;
            if kind == "notes.create" {
                v.payload["space_id"] = json!(space.id);
            } else {
                v.target = Some(Target {
                    id: page.id.as_uuid(),
                    reference: page.key.parse().unwrap(),
                });
            }
            let outsider = fx.cx_of(3).await;
            assert!(h.validate(&outsider, &v, None).await.is_err());
            assert!(h.render_diff(&outsider, &v).await.is_err());
        }
        _ => unreachable!(),
    }
}
macro_rules! obligations {
    ($kind:literal,$a:ident,$b:ident,$c:ident,$d:ident,$e:ident,$f:ident) => {
        #[tokio::test]
        async fn $a() {
            obligation($kind, 1).await;
        }
        #[tokio::test]
        async fn $b() {
            obligation($kind, 2).await;
        }
        #[tokio::test]
        async fn $c() {
            obligation($kind, 3).await;
        }
        #[tokio::test]
        async fn $d() {
            obligation($kind, 4).await;
        }
        #[tokio::test]
        async fn $e() {
            obligation($kind, 5).await;
        }
        #[tokio::test]
        async fn $f() {
            obligation($kind, 6).await;
        }
    };
}
obligations!(
    "notes.create",
    create_ledger_and_fence,
    create_certain_errors,
    create_authorizes_reviewer,
    create_revert_conflicts,
    create_settle_only_fences,
    create_redacts
);
obligations!(
    "notes.attach",
    attach_ledger_and_fence,
    attach_certain_errors,
    attach_authorizes_reviewer,
    attach_revert_conflicts,
    attach_settle_only_fences,
    attach_redacts
);

#[tokio::test]
async fn creation_revert_conflicts_when_a_human_update_is_committed_before_projection() {
    let (fx, h, view) = fixture("notes.create").await;
    let cx = fx.cx_of(ADMIN).await;
    let applied = apply(h.as_ref(), &cx, &view, 1).await.unwrap();
    let id = applied.created_id.unwrap();
    let key = applied.created_ref.as_ref().unwrap().to_string();
    let projected = fx.projection(id).await.0;
    let update = fx.append_update(id, "Human revision").await;
    let committed = fx.write_update(id, ADMIN, &update, false).await;
    assert!(committed > projected);
    assert_eq!(fx.projection(id).await.0, projected);

    let result = h
        .revert(
            &cx,
            &RevertCall {
                view: &view,
                applied: &applied,
                attempt: Attempt(1),
            },
        )
        .await;
    assert!(
        matches!(result, Err(ApplyError::Conflict { .. })),
        "{result:?}"
    );
    assert!(fx.service.get(&cx, &key).await.is_ok());
}

#[tokio::test]
async fn creation_diff_survives_the_shell_binding_the_created_target() {
    let (fx, h, mut view) = fixture("notes.create").await;
    let cx = fx.cx_of(ADMIN).await;
    let expected = serde_json::to_value(h.render_diff(&cx, &view).await.unwrap()).unwrap();
    let applied = apply(h.as_ref(), &cx, &view, 1).await.unwrap();
    view.target = Some(Target {
        id: applied.created_id.unwrap(),
        reference: applied.created_ref.clone().unwrap(),
    });

    // A submitted creation still cannot name an existing target.
    assert!(matches!(
        h.validate(&cx, &view, None).await,
        Err(ApplyError::Refused {
            code: ErrorCode::ValidationFailed,
            ..
        })
    ));
    view.state = ProposalState::Applied;
    view.applied = Some(applied);
    assert_eq!(
        serde_json::to_value(h.render_diff(&cx, &view).await.unwrap()).unwrap(),
        expected
    );
}

#[tokio::test]
async fn attaching_an_existing_ref_is_a_noop_and_its_revert_keeps_it() {
    let (fx, h, v) = fixture("notes.attach").await;
    let cx = fx.cx_of(ADMIN).await;
    let key = v.target.as_ref().unwrap().reference.to_string();
    let input = AttachNote {
        target: v.payload["target"].as_str().unwrap().into(),
    };
    fx.service.attach(&cx, &key, input.clone()).await.unwrap();
    let a = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(a.inverse["noop"], true);
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &a,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert!(
        fx.service
            .get(&cx, &key)
            .await
            .unwrap()
            .attached
            .iter()
            .any(|r| r.reference == input.target)
    );
}

#[tokio::test]
async fn creation_attachment_classes_are_required_to_read_the_proposal() {
    let (fx, h, mut v) = fixture("notes.create").await;
    let space = fx.workspace("Fictional classified attachments").await;
    let target = fx.note(ADMIN, &space, "Fictional classified target").await;
    sqlx::query("UPDATE notes.note SET data_class='crm.pii' WHERE id=$1")
        .bind(target.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET data_class='crm.pii' WHERE id=$1")
        .bind(target.id.as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    v.payload["attach_to"] = json!([target.key]);
    let ordinary = fx.cx_of(ADMIN).await;
    let mut principal = ordinary.principal().clone();
    principal.data_classes = wrapt_core::principal::DataClassSet::ALL;
    let privileged = Ctx::builder(ordinary.actor().clone(), principal, fx.deps.clock.clone())
        .build()
        .unwrap();
    let validated = h.validate(&privileged, &v, None).await.unwrap();
    assert!(
        validated
            .field_classes
            .contains(&"crm.pii".parse().unwrap())
    );
    assert!(h.validate(&ordinary, &v, None).await.is_err());
    assert!(h.render_diff(&ordinary, &v).await.is_err());
}

#[tokio::test]
async fn attachment_revert_checks_identity_and_detach_records_actual_changes() {
    let (fx, h, mut v) = fixture("notes.attach").await;
    let cx = fx.cx_of(ADMIN).await;
    let key = v.target.as_ref().unwrap().reference.to_string();
    let input = AttachNote {
        target: v.payload["target"].as_str().unwrap().into(),
    };
    let attached = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    fx.service.detach(&cx, &key, input.clone()).await.unwrap();
    fx.service.attach(&cx, &key, input.clone()).await.unwrap();
    assert!(matches!(
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &attached,
                attempt: Attempt(1)
            }
        )
        .await,
        Err(ApplyError::Conflict { .. })
    ));
    v.id = ProposalId::new();
    v.payload["op"] = json!("detach");
    let detached = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(detached.inverse["noop"], false);
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &detached,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert_eq!(fx.service.get(&cx, &key).await.unwrap().attached.len(), 1);
    v.id = ProposalId::new();
    let detached = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    v.id = ProposalId::new();
    let absent = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(absent.inverse["noop"], true);
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &absent,
            attempt: Attempt(1),
        },
    )
    .await
    .unwrap();
    assert!(fx.service.get(&cx, &key).await.unwrap().attached.is_empty());
    // Re-adding the detached ref makes the first detach's inverse conflict.
    fx.service.attach(&cx, &key, input).await.unwrap();
    v.id = ProposalId::new();
    assert!(matches!(
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &detached,
                attempt: Attempt(1)
            }
        )
        .await,
        Err(ApplyError::Conflict { .. })
    ));
}

#[tokio::test]
async fn housekeeping_expires_tool_requests_after_24_hours() {
    let fx = Fx::new().await;
    sqlx::query("INSERT INTO notes.tool_request(actor_key,idempotency_key,tool,request_hash,result,created_at) VALUES ('fictional','old','notes.attach','hash','{}',now()-interval '25 hours'),('fictional','new','notes.attach','hash','{}',now())").execute(fx.test.admin()).await.unwrap();
    let cx = fx.cx_of(ADMIN).await;
    let mut tx = wrapt_db::Tx::begin(fx.test.db(), wrapt_notes::SCHEMA, &cx)
        .await
        .unwrap();
    fx.jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("notes.housekeeping", &json!({})),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    wrapt_testkit::jobs::drain_until_idle(
        &fx.jobs,
        fx.test.db(),
        wrapt_testkit::jobs::DrainOptions::new(),
    )
    .await
    .unwrap();
    let keys: Vec<String> = sqlx::query_scalar("SELECT idempotency_key FROM notes.tool_request")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(keys, vec!["new"]);
}

#[tokio::test]
async fn agents_attach_and_detach_only_with_direct_grant_and_page_policy() {
    let fx = Fx::new().await;
    let space = fx.workspace("Fictional attachments").await;
    let page = fx.note(2, &space, "Page").await;
    let target = fx.note(2, &space, "Target").await;
    let direct = fx.agent_cx_as(2, "TH-7", PolicyMode::Direct, None);
    let input = AttachNote { target: target.key };
    assert_eq!(
        fx.service
            .attach(&direct, &page.key, input.clone())
            .await
            .unwrap()
            .attached
            .len(),
        1
    );
    assert!(
        fx.service
            .detach(&direct, &page.key, input.clone())
            .await
            .unwrap()
            .attached
            .is_empty()
    );
    for mode in [PolicyMode::Review, PolicyMode::RecordOnly, PolicyMode::Deny] {
        let agent = fx.agent_cx_as(2, "TH-7", mode, None);
        assert!(
            fx.service
                .attach(&agent, &page.key, input.clone())
                .await
                .is_err()
        );
    }
    for policy in [
        wrapt_notes_api::AgentPolicy::Review,
        wrapt_notes_api::AgentPolicy::ReadOnly,
    ] {
        fx.service
            .update(
                &fx.cx_of(2).await,
                &page.key,
                NotePatch {
                    agent_policy: Some(Some(policy)),
                    ..NotePatch::default()
                },
                None,
            )
            .await
            .unwrap();
        assert!(
            fx.service
                .attach(&direct, &page.key, input.clone())
                .await
                .is_err()
        );
    }
}

struct NoSearch;
#[async_trait::async_trait]
impl wrapt_search_api::SearchService for NoSearch {
    async fn query(
        &self,
        _: &Ctx,
        _: wrapt_search_api::SearchRequest,
    ) -> Result<wrapt_search_api::SearchResults, wrapt_search_api::SearchError> {
        Err(wrapt_search_api::SearchError::Unavailable)
    }
}
fn tools(fx: &Fx, ops: Option<wrapt_notes::collab::DocOps>) -> Vec<wrapt_mcp_api::ToolSpec> {
    let late = wrapt_notes::LateNotesTools::new();
    late.set(fx.deps.clone(), Arc::new(NoSearch));
    if let Some(ops) = ops {
        late.set_ops(ops);
    }
    wrapt_notes::mcp_tools(late)
}
async fn call(
    tools: &[wrapt_mcp_api::ToolSpec],
    cx: &Ctx,
    name: &str,
    args: Value,
) -> Result<wrapt_mcp_api::ToolOutput, wrapt_mcp_api::ToolError> {
    let tool = tools.iter().find(|t| t.name == name).unwrap();
    (tool.handler)(wrapt_mcp_api::ToolCall {
        cx: cx.clone(),
        args,
    })
    .await
}
#[tokio::test]
async fn detailed_edit_preserves_pending_recorded_and_automatic_gate_results() {
    use wrapt_shell_api::{Applied, GateOutcome};
    let fx = Fx::new().await;
    let space = fx.workspace("Fictional gates").await;
    let page = fx.page_with(2, &space, "Gate page", "alpha").await;
    let tools = tools(&fx, None);
    let cx = fx.agent_cx_as(2, "TH-7", PolicyMode::Review, None);
    for (answer, status, settling) in [
        (
            GateOutcome::Proposed("PC-1".parse().unwrap()),
            "proposed",
            false,
        ),
        (
            GateOutcome::Pending("PC-1".parse().unwrap()),
            "proposed",
            true,
        ),
        (
            GateOutcome::Recorded("PC-1".parse().unwrap()),
            "recorded",
            false,
        ),
        (
            GateOutcome::Applied {
                key: "PC-1".parse().unwrap(),
                applied: Applied {
                    version: Some(wrapt_core::Version::try_from(9).unwrap()),
                    created_ref: None,
                    created_id: None,
                    at: fx.deps.clock.now(),
                    inverse: json!({"result":{"doc_version":9,"summary":{"changed":1,"inserted":0,"deleted":0},"changed_markdown":"gamma","agent_edit_id":null}}),
                },
            },
            "applied",
            false,
        ),
    ] {
        *fx.gate.answer.lock().unwrap() = Some(Ok(answer));
        let args = json!({"key":page.key,"ops":[{"op":"str_replace","old":"alpha","new":"gamma"}],"idempotency_key":format!("{status}-{settling}")});
        let out = call(&tools, &cx, "notes.edit", args.clone()).await.unwrap();
        assert_eq!(out.value["status"], status);
        assert_eq!(out.value["proposal"], "PC-1");
        assert_eq!(out.value["settling"] == true, settling);
        assert_eq!(
            call(&tools, &cx, "notes.edit", args).await.unwrap().value,
            out.value
        );
        if status == "applied" {
            assert_eq!(out.value["version"], 9);
            assert_eq!(
                out.value["changed_markdown"],
                json!({"trust":"untrusted","source":page.key,"text":"gamma"})
            );
        }
    }
}
async fn revert_policy(mode: PolicyMode, status: &str) {
    use crate::support::collab::{Collab, fast};
    use wrapt_notes::collab::DocOps;
    use wrapt_notes_api::{EditMode, EditOp, EditRequest};
    let fx = Fx::new().await;
    let space = fx.workspace("Fictional undo").await;
    let page = fx.page_with(2, &space, "Undo page", "alpha").await;
    let mut collab = Collab::leader(&fx.deps, fast()).await;
    let ops = DocOps::with_runtime(collab.rt.clone());
    let service = wrapt_notes::service_with_ops(fx.deps.clone(), ops.clone());
    let editor = fx.agent_cx_as(2, "TH-7", PolicyMode::Direct, None);
    let edit = service
        .edit(
            &editor,
            &page.key,
            EditRequest {
                ops: vec![EditOp::StrReplace {
                    old: "alpha".into(),
                    new: "gamma".into(),
                }],
                mode: EditMode::Auto,
                base_version: None,
                idempotency_key: None,
                reason: None,
                confidence: None,
            },
        )
        .await
        .unwrap();
    let tools = tools(&fx, Some(ops));
    let cx = fx.agent_cx_as(2, "TH-7", mode, None);
    let args = json!({"agent_edit_id":edit.agent_edit_id,"idempotency_key":"undo"});
    let out = call(&tools, &cx, "notes.revert_edit", args.clone()).await;
    if status == "forbidden" {
        assert_eq!(out.unwrap_err().code, ErrorCode::Forbidden);
    } else {
        let out = out.unwrap();
        assert_eq!(out.value["status"], status);
        let replay = call(&tools, &cx, "notes.revert_edit", args.clone())
            .await
            .unwrap();
        assert_eq!(out, replay);
        let mut changed = args.clone();
        changed["reason"] = json!("changed request");
        assert_eq!(
            call(&tools, &cx, "notes.revert_edit", changed)
                .await
                .unwrap_err()
                .code,
            ErrorCode::IdempotencyKeyReused
        );
        if status == "applied" {
            let mut again = args;
            again["idempotency_key"] = json!("undo-again");
            assert_eq!(
                call(&tools, &cx, "notes.revert_edit", again)
                    .await
                    .unwrap()
                    .value["already_reverted"],
                true
            );
        }
    }
    let reverted: bool =
        sqlx::query_scalar("SELECT reverted_at IS NOT NULL FROM notes.agent_edit WHERE id=$1")
            .bind(edit.agent_edit_id.unwrap())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(reverted, status == "applied");
    let content = service
        .content(
            &fx.cx_of(2).await,
            &page.key,
            wrapt_notes_api::ContentFormat::Markdown,
        )
        .await
        .unwrap();
    assert_eq!(
        content.body.as_str().unwrap().contains("gamma"),
        status != "applied"
    );
    collab.stop().await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_direct() {
    revert_policy(PolicyMode::Direct, "applied").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_review() {
    revert_policy(PolicyMode::Review, "applied").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_direct_above() {
    revert_policy(
        PolicyMode::DirectAbove {
            min_confidence: wrapt_core::agent::Confidence::from_thousandths(500).unwrap(),
        },
        "applied",
    )
    .await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_record_only() {
    revert_policy(PolicyMode::RecordOnly, "recorded").await;
}
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_deny() {
    revert_policy(PolicyMode::Deny, "forbidden").await;
}
