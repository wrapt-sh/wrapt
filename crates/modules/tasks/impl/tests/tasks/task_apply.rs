//! The Tasks ApplyHandlers' six obligations and the R1/R5 inverse regressions.
use crate::support::{Fx, create, guest, member};
use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_core::{Ctx, ErrorCode};
use wrapt_shell_api::{
    ApplyCall, ApplyError, ApplyHandler, Attempt, Operation, ProposalClass, ProposalId,
    ProposalState, ProposalView, RevertCall, Settled, Target,
};
use wrapt_tasks::{LateTasks, apply_handlers};
use wrapt_tasks_api::{EditDescription, Task, TaskPatch};

fn handler(fx: &Fx, kind: &str) -> Arc<dyn ApplyHandler> {
    let late = LateTasks::new();
    late.set(fx.deps.clone());
    apply_handlers(late)
        .into_iter()
        .find(|h| h.kind() == kind)
        .unwrap()
}
fn view(task: &Task, cx: &Ctx, kind: &str, payload: Value) -> ProposalView {
    ProposalView {
        id: ProposalId::new(),
        key: "PC-1".parse().unwrap(),
        kind: kind.into(),
        class: if kind == "tasks.edit_description" {
            ProposalClass::LongText
        } else {
            ProposalClass::EntityPatch
        },
        state: ProposalState::Pending,
        target: Some(Target {
            reference: task.key.parse().unwrap(),
            id: task.id.as_uuid(),
        }),
        base_version: Some(task.version),
        payload,
        edits: None,
        validated: None,
        applied: None,
        proposer: cx.actor().clone(),
        created_by: cx.actor().user_id(),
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
async fn all_handlers_replay_before_authorization_and_fence_apply_and_revert() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let proposer = fx.agent_cx(false);
    for kind in ["tasks.update", "tasks.edit_description", "tasks.link"] {
        let task = fx
            .service
            .create(&cx, create("Fictional work"))
            .await
            .unwrap();
        let target = fx
            .service
            .create(&cx, create("Fictional related work"))
            .await
            .unwrap();
        let payload = match kind {
            "tasks.update" => {
                json!({"base_version":task.version,"patch":{"title":"Changed"},"changes":[]})
            }
            "tasks.edit_description" => json!({"ops":[{"op":"append","markdown":"\nAddition"}]}),
            _ => {
                json!({"base_version":task.version,"op":"add","kind":"blocks","target":target.key})
            }
        };
        let h = handler(&fx, kind);
        let mut v = view(&task, &proposer, kind, payload);
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(3)).await.unwrap(),
            Settled::NotApplied
        );
        assert_eq!(
            apply(h.as_ref(), &cx, &v, 3).await.unwrap_err(),
            ApplyError::Fenced
        );
        let done = apply(h.as_ref(), &cx, &v, 4).await.unwrap();
        assert_eq!(
            apply(h.as_ref(), &fx.cx(guest(3)), &v, 1).await.unwrap(),
            done
        );
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(9)).await.unwrap(),
            Settled::Applied(done.clone())
        );
        v.applied = Some(done.clone());
        assert_eq!(
            h.settle(v.id, Operation::Revert, Attempt(7)).await.unwrap(),
            Settled::NotApplied
        );
        assert_eq!(
            h.revert(
                &cx,
                &RevertCall {
                    view: &v,
                    applied: &done,
                    attempt: Attempt(7)
                }
            )
            .await
            .unwrap_err(),
            ApplyError::Fenced
        );
        let reverted = h
            .revert(
                &cx,
                &RevertCall {
                    view: &v,
                    applied: &done,
                    attempt: Attempt(8),
                },
            )
            .await
            .unwrap();
        assert_eq!(
            h.revert(
                &fx.cx(guest(3)),
                &RevertCall {
                    view: &v,
                    applied: &done,
                    attempt: Attempt(1)
                }
            )
            .await
            .unwrap(),
            reverted
        );
        assert_eq!(
            h.settle(v.id, Operation::Revert, Attempt(9)).await.unwrap(),
            Settled::Reverted(reverted)
        );
    }
}

#[tokio::test]
async fn description_revert_preserves_the_human_edit_between_submission_and_approval() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Fictional description");
    input.description_md = Some("alpha\nbeta\n".into());
    let task = fx.service.create(&cx, input).await.unwrap();
    let h = handler(&fx, "tasks.edit_description");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"ops":[{"op":"str_replace","old":"alpha","new":"ALPHA"}],"before_md":"alpha\nbeta\n","after_md":"ALPHA\nbeta\n"}),
    );
    let human = fx
        .service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                markdown: "alpha\nhuman edit\n".into(),
                base_rev: task.description_rev,
            },
            None,
        )
        .await
        .unwrap();
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(done.inverse["before_md"], human.description_md);
    assert_eq!(done.inverse["before_rev"], human.description_rev);
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().description_md,
        human.description_md
    );
}

#[tokio::test]
async fn all_handlers_refuse_unauthorized_fresh_writes_and_redact_unreadable_targets() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Private fictional work");
    input.visibility = Some(wrapt_tasks_api::TaskVisibility::Restricted);
    let task = fx.service.create(&cx, input).await.unwrap();
    let target = fx.service.create(&cx, create("Other")).await.unwrap();
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":1,"patch":{"title":"Changed"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"addition"}]}),
        ),
        (
            "tasks.link",
            json!({"base_version":1,"op":"add","kind":"blocks","target":target.key}),
        ),
    ] {
        let h = handler(&fx, kind);
        let v = view(&task, &fx.agent_cx(false), kind, payload);
        let outsider = fx.cx(member(2));
        assert!(h.validate(&outsider, &v, None).await.is_err());
        assert!(h.render_diff(&outsider, &v).await.is_err());
        assert!(
            apply(h.as_ref(), &outsider, &v, 1)
                .await
                .unwrap_err()
                .is_certain()
        );
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
            Settled::NotApplied
        );
    }
}

async fn saved_link_proposal(fx: &Fx, cx: &Ctx) -> (Arc<dyn ApplyHandler>, ProposalView, Task) {
    let task = fx.service.create(cx, create("Shared work")).await.unwrap();
    let mut input = create("Private related work");
    input.visibility = Some(wrapt_tasks_api::TaskVisibility::Restricted);
    let private = fx.service.create(cx, input).await.unwrap();
    let public = fx
        .service
        .create(cx, create("Public related work"))
        .await
        .unwrap();
    for target in [&private, &public] {
        fx.service
            .add_relation(
                cx,
                &task.key,
                wrapt_tasks_api::NewRelation {
                    kind: wrapt_tasks_api::RelationKind::Blocks,
                    target: target.key.clone(),
                },
                None,
            )
            .await
            .unwrap();
    }
    let task = fx.service.get(cx, &task.key).await.unwrap();
    let h = handler(fx, "tasks.link");
    let mut v = view(
        &task,
        cx,
        h.kind(),
        json!({"base_version":task.version,"op":"add","kind":"about","target":public.key}),
    );
    v.validated = Some(json!(h.validate(cx, &v, None).await.unwrap().current));
    (h, v, private)
}

#[tokio::test]
async fn link_diff_hides_saved_links_the_reader_cannot_see() {
    let fx = Fx::new().await;
    let proposer = fx.cx(member(1));
    let (h, v, private) = saved_link_proposal(&fx, &proposer).await;
    let wrapt_shell_api::DiffDoc::EntityPatch { rows } =
        h.render_diff(&proposer, &v).await.unwrap()
    else {
        panic!()
    };
    assert_eq!(rows[0].before, v.validated.as_ref().unwrap()["links"]);
    assert_eq!(rows[0].after["target"], v.payload["target"]);
    assert!(rows[0].before.to_string().contains(&private.key));
    let private_link = rows[0]
        .before
        .as_array()
        .unwrap()
        .iter()
        .find(|link| link["target"] == private.key)
        .unwrap()["id"]
        .clone();
    let wrapt_shell_api::DiffDoc::EntityPatch { rows } =
        h.render_diff(&fx.cx(member(2)), &v).await.unwrap()
    else {
        panic!()
    };
    assert!(
        !rows[0].before.to_string().contains(&private.key),
        "private saved link leaked to another reader: {}",
        rows[0].before
    );
    assert!(
        !rows[0]
            .before
            .to_string()
            .contains(private_link.as_str().unwrap())
    );
    assert_eq!(rows[0].before.as_array().unwrap().len(), 1);
    assert_eq!(rows[0].after["target"], v.payload["target"]);

    let mut hidden_target = v.clone();
    hidden_target.payload["target"] = json!(private.key);
    assert!(
        h.render_diff(&fx.cx(member(2)), &hidden_target)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn link_diff_hides_saved_links_after_access_is_revoked() {
    let fx = Fx::new().await;
    let proposer = fx.cx(member(1));
    let (h, v, private) = saved_link_proposal(&fx, &proposer).await;
    assert!(
        serde_json::to_string(&h.render_diff(&proposer, &v).await.unwrap())
            .unwrap()
            .contains(&private.key)
    );
    fx.service
        .set_visibility(
            &Ctx::system("tasks.tests.revoke", fx.clock.clone()),
            &private.key,
            wrapt_tasks_api::SetVisibility {
                visibility: wrapt_tasks_api::TaskVisibility::Restricted,
                principals: vec![],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(fx.service.get(&proposer, &private.key).await.is_err());
    let wrapt_shell_api::DiffDoc::EntityPatch { rows } =
        h.render_diff(&proposer, &v).await.unwrap()
    else {
        panic!()
    };
    assert!(
        !rows[0].before.to_string().contains(&private.key),
        "private saved link leaked after access was revoked: {}",
        rows[0].before
    );
    assert_eq!(rows[0].before.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn update_checks_stale_inverse_conflict_and_forbidden_fields() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Before")).await.unwrap();
    let h = handler(&fx, "tasks.update");
    for field in ["visibility", "deleted_at", "archived_at"] {
        let v = view(
            &task,
            &fx.agent_cx(false),
            h.kind(),
            json!({"base_version":1,"patch":{field:"org"},"changes":[]}),
        );
        assert!(matches!(
            apply(h.as_ref(), &cx, &v, 1).await,
            Err(ApplyError::Refused {
                code: ErrorCode::Forbidden,
                ..
            })
        ));
    }
    let mut v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"patch":{"title":"After"},"changes":[{"field":"title","label":"Title","value_type":"text","before":"FORGED","after":"After"}]}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(done.inverse["title"], "Before");
    v.id = ProposalId::new();
    assert!(matches!(
        apply(h.as_ref(), &cx, &v, 1).await,
        Err(ApplyError::Stale { .. })
    ));
    fx.service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                title: Some("Human".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(3)
            }
        )
        .await,
        Err(ApplyError::Conflict { .. })
    ));
}

#[tokio::test]
async fn existing_relation_is_an_applied_noop_and_revert_keeps_it() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Work")).await.unwrap();
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    let relation = fx
        .service
        .add_relation(
            &cx,
            &task.key,
            wrapt_tasks_api::NewRelation {
                kind: wrapt_tasks_api::RelationKind::Blocks,
                target: target.key.clone(),
            },
            None,
        )
        .await
        .unwrap();
    let task = fx.service.get(&cx, &task.key).await.unwrap();
    let h = handler(&fx, "tasks.link");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":task.version,"op":"add","kind":"blocks","target":target.key}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    assert_eq!(done.inverse["noop"], true);
    assert_eq!(done.inverse["relation_or_link_id"], json!(relation.id));
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let present: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM tasks.relation WHERE id=$1)")
            .bind(relation.id.as_uuid())
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(present);
}

#[tokio::test]
async fn link_revert_conflicts_after_remove_and_readd_and_duplicate_is_unsupported() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let h = handler(&fx, "tasks.link");
    for kind in ["blocks", "duplicate_of"] {
        let task = fx.service.create(&cx, create("Work")).await.unwrap();
        let target = fx.service.create(&cx, create("Target")).await.unwrap();
        let v = view(
            &task,
            &fx.agent_cx(false),
            h.kind(),
            json!({"base_version":1,"op":"add","kind":kind,"target":target.key}),
        );
        let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
        if kind == "duplicate_of" {
            assert_eq!(
                h.revert(
                    &cx,
                    &RevertCall {
                        view: &v,
                        applied: &done,
                        attempt: Attempt(2)
                    }
                )
                .await
                .unwrap_err(),
                ApplyError::Unsupported
            );
            assert!(
                serde_json::to_string(&h.render_diff(&cx, &v).await.unwrap())
                    .unwrap()
                    .contains("cannot be reverted")
            );
        } else {
            let id = serde_json::from_value(done.inverse["relation_or_link_id"].clone()).unwrap();
            fx.service
                .remove_relation(&cx, &task.key, id, None)
                .await
                .unwrap();
            fx.service
                .add_relation(
                    &cx,
                    &task.key,
                    wrapt_tasks_api::NewRelation {
                        kind: wrapt_tasks_api::RelationKind::Blocks,
                        target: target.key.clone(),
                    },
                    None,
                )
                .await
                .unwrap();
            assert!(matches!(
                h.revert(
                    &cx,
                    &RevertCall {
                        view: &v,
                        applied: &done,
                        attempt: Attempt(2)
                    }
                )
                .await,
                Err(ApplyError::Conflict { .. })
            ));
        }
    }
}

#[tokio::test]
async fn description_conflicts_on_unresolved_operations_and_later_description_edit() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Work")).await.unwrap();
    let h = handler(&fx, "tasks.edit_description");
    let bad = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"ops":[{"op":"str_replace","old":"missing fictional text","new":"replacement"}]}),
    );
    assert!(matches!(
        apply(h.as_ref(), &cx, &bad, 1).await,
        Err(ApplyError::Stale { .. })
    ));
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"ops":[{"op":"append","markdown":"Addition"}]}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    let now = fx.service.get(&cx, &task.key).await.unwrap();
    fx.service
        .edit_description(
            &cx,
            &task.key,
            EditDescription {
                markdown: "Human edit".into(),
                base_rev: now.description_rev,
            },
            None,
        )
        .await
        .unwrap();
    assert!(matches!(
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(2)
            }
        )
        .await,
        Err(ApplyError::Conflict { .. })
    ));
}

#[tokio::test]
async fn all_handlers_report_unknown_for_commit_failure_without_recording_an_effect() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let proposer = fx.agent_cx(false);
    let task = fx.service.create(&cx, create("Work")).await.unwrap();
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    // A deferred fixture FK permits the write and deliberately rejects COMMIT for agent attribution.
    sqlx::raw_sql("CREATE TABLE tasks.fictional_handler_actor (actor jsonb PRIMARY KEY); INSERT INTO tasks.fictional_handler_actor SELECT DISTINCT updated_via FROM tasks.task; ALTER TABLE tasks.task ADD CONSTRAINT fictional_commit_failure FOREIGN KEY (updated_via) REFERENCES tasks.fictional_handler_actor(actor) DEFERRABLE INITIALLY DEFERRED")
        .execute(fx.test.admin()).await.unwrap();
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":1,"patch":{"title":"Changed"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"addition"}]}),
        ),
        (
            "tasks.link",
            json!({"base_version":1,"op":"add","kind":"blocks","target":target.key}),
        ),
    ] {
        let h = handler(&fx, kind);
        let v = view(&task, &proposer, kind, payload);
        assert!(matches!(
            apply(h.as_ref(), &cx, &v, 1).await,
            Err(ApplyError::Unknown(_))
        ));
        assert_eq!(
            fx.service.get(&cx, &task.key).await.unwrap().version,
            task.version
        );
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(1)).await.unwrap(),
            Settled::NotApplied
        );
    }
}

#[tokio::test]
async fn all_handlers_settle_serializes_with_a_late_apply_before_authorization() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":1,"patch":{"title":"Changed"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"addition"}]}),
        ),
        (
            "tasks.link",
            json!({"base_version":1,"op":"add","kind":"blocks","target":"T-999"}),
        ),
    ] {
        let task = fx.service.create(&cx, create("Work")).await.unwrap();
        let h = handler(&fx, kind);
        let v = view(&task, &fx.agent_cx(false), kind, payload);
        let mut held = fx.tx().await;
        sqlx::query("INSERT INTO tasks.apply_ledger (proposal_id,operation,fenced_through) VALUES ($1,'apply',5)").bind(v.id.as_uuid()).execute(&mut *held).await.unwrap();
        let (other, caller, proposal) = (h.clone(), cx.clone(), v.clone());
        let late = tokio::spawn(async move { apply(other.as_ref(), &caller, &proposal, 1).await });
        tokio::time::timeout(std::time::Duration::from_secs(10),async {loop {let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(fx.test.admin()).await.unwrap();if blocked{break;}tokio::task::yield_now().await;}}).await.unwrap();
        held.commit().await.unwrap();
        assert_eq!(late.await.unwrap().unwrap_err(), ApplyError::Fenced);
        assert_eq!(
            h.settle(v.id, Operation::Apply, Attempt(5)).await.unwrap(),
            Settled::NotApplied
        );
    }
}

#[tokio::test]
async fn update_revert_restores_custom_fields_removed_by_a_type_change() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let mut input = create("Typed work");
    input
        .custom
        .insert("component".into(), json!("Fictional worker"));
    let task = fx.service.create(&cx, input).await.unwrap();
    let h = handler(&fx, "tasks.update");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"patch":{"type":"ab"},"changes":[]}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let restored = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(restored.custom, task.custom);
    assert_eq!(restored.description_md, task.description_md);
}

#[tokio::test]
async fn update_reviewer_edits_render_the_effective_patch_and_authoritative_inverse() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Before")).await.unwrap();
    let h = handler(&fx, "tasks.update");
    let mut v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"patch":{"title":"Proposed"},"changes":[{"field":"title","label":"Title","value_type":"text","before":"Forged","after":"Proposed"}]}),
    );
    v.edits = Some(json!({"title":"Reviewer edit"}));
    let validated = h.validate(&cx, &v, v.edits.as_ref()).await.unwrap();
    assert_eq!(validated.current["title"], "Before");
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    v.applied = Some(done.clone());
    let diff = h.render_diff(&cx, &v).await.unwrap();
    let wrapt_shell_api::DiffDoc::EntityPatch { rows } = diff else {
        panic!()
    };
    assert_eq!(rows[0].before, "Before");
    assert_eq!(rows[0].after, "Reviewer edit");
    assert_eq!(rows[0].proposed, Some(json!("Proposed")));
    assert_eq!(rows[0].edited, Some(true));
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().title,
        "Before"
    );
}

#[tokio::test]
async fn all_handlers_publish_field_classes_and_never_return_classed_values_to_other_readers() {
    use wrapt_core::principal::{DataClass, DataClassSet};
    let fx = Fx::new().await;
    let cx = fx.cx(member(1).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii])));
    let target = fx.service.create(&cx, create("Other")).await.unwrap();
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":1,"patch":{"title":"Classed new title"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"Classed addition"}]}),
        ),
        (
            "tasks.link",
            json!({"base_version":1,"op":"add","kind":"blocks","target":target.key}),
        ),
    ] {
        let task = fx
            .service
            .create(&cx, create("Classed fictional work"))
            .await
            .unwrap();
        sqlx::query("UPDATE tasks.task SET data_class='crm.pii' WHERE id=$1")
            .bind(task.id.as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap();
        sqlx::query("UPDATE graph.entity SET data_class='crm.pii' WHERE id=$1")
            .bind(task.id.as_uuid())
            .execute(fx.test.admin())
            .await
            .unwrap();
        let h = handler(&fx, kind);
        let v = view(&task, &fx.agent_cx(false), kind, payload);
        assert_eq!(
            h.validate(&cx, &v, None).await.unwrap().field_classes,
            vec![DataClass::CrmPii]
        );
        assert!(h.validate(&fx.cx(member(2)), &v, None).await.is_err());
        assert!(h.render_diff(&fx.cx(member(2)), &v).await.is_err());
        let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
        assert!(
            h.revert(
                &fx.cx(member(2)),
                &RevertCall {
                    view: &v,
                    applied: &done,
                    attempt: Attempt(2)
                }
            )
            .await
            .unwrap_err()
            .is_certain()
        );
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(3),
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn all_handlers_authorize_fresh_apply_and_every_revert_with_the_callers_write_scope() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let reader = fx.cx(member(1).with_scopes(
        ["tasks:read".parse().unwrap(), "links:read".parse().unwrap()]
            .into_iter()
            .collect(),
    ));
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":1,"patch":{"title":"Changed"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"addition"}]}),
        ),
        (
            "tasks.link",
            json!({"base_version":1,"op":"add","kind":"blocks","target":target.key}),
        ),
    ] {
        let task = fx
            .service
            .create(&cx, create("Readable work"))
            .await
            .unwrap();
        let h = handler(&fx, kind);
        let v = view(&task, &fx.agent_cx(false), kind, payload);
        assert!(h.render_diff(&reader, &v).await.is_ok());
        assert!(matches!(
            apply(h.as_ref(), &reader, &v, 1).await,
            Err(ApplyError::Refused {
                code: ErrorCode::Forbidden,
                ..
            })
        ));
        let done = apply(h.as_ref(), &cx, &v, 2).await.unwrap();
        assert!(matches!(
            h.revert(
                &reader,
                &RevertCall {
                    view: &v,
                    applied: &done,
                    attempt: Attempt(3)
                }
            )
            .await,
            Err(ApplyError::Refused {
                code: ErrorCode::Forbidden,
                ..
            })
        ));
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(4),
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn relation_metadata_uses_the_proposers_accountable_user_on_approval() {
    let fx = Fx::new().await;
    let owner = fx.cx(member(1));
    let reviewer = fx.cx(member(2));
    let task = fx.service.create(&owner, create("Work")).await.unwrap();
    let target = fx.service.create(&owner, create("Target")).await.unwrap();
    let h = handler(&fx, "tasks.link");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"op":"add","kind":"blocks","target":target.key}),
    );
    let done = apply(h.as_ref(), &reviewer, &v, 1).await.unwrap();
    let id: uuid::Uuid =
        serde_json::from_value(done.inverse["relation_or_link_id"].clone()).unwrap();
    let created_by: uuid::Uuid =
        sqlx::query_scalar("SELECT created_by FROM tasks.relation WHERE id=$1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(created_by, crate::support::user(1).as_uuid());
}

#[tokio::test]
async fn graph_link_inverse_preserves_noops_and_unrelated_task_edits() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Work")).await.unwrap();
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    let h = handler(&fx, "tasks.link");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"op":"add","kind":"about","target":target.key}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    let current = fx.service.get(&cx, &task.key).await.unwrap();
    let noop_view = view(
        &current,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":current.version,"op":"add","kind":"about","target":target.key}),
    );
    let noop = apply(h.as_ref(), &cx, &noop_view, 1).await.unwrap();
    assert_eq!(noop.inverse["noop"], true);
    h.revert(
        &cx,
        &RevertCall {
            view: &noop_view,
            applied: &noop,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    fx.service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                priority: Some(wrapt_tasks_api::Priority::Low),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().priority,
        wrapt_tasks_api::Priority::Low
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE kind='about'")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn removed_relation_revert_restores_the_exact_row_and_reports_its_id_in_the_event() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Work")).await.unwrap();
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    let original = fx
        .service
        .add_relation(
            &cx,
            &task.key,
            wrapt_tasks_api::NewRelation {
                kind: wrapt_tasks_api::RelationKind::Blocks,
                target: target.key.clone(),
            },
            None,
        )
        .await
        .unwrap();
    let task = fx.service.get(&cx, &task.key).await.unwrap();
    let h = handler(&fx, "tasks.link");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":task.version,"op":"remove","kind":"blocks","target":target.key}),
    );
    fx.clock.advance(jiff::SignedDuration::from_secs(1));
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let row: (uuid::Uuid, wrapt_core::Timestamp, uuid::Uuid) =
        sqlx::query_as("SELECT id,created_at,created_by FROM tasks.relation")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        row,
        (
            original.id.as_uuid(),
            original.created_at,
            original.created_by.as_uuid()
        )
    );
    use sqlx::Row;
    let events = fx.events("tasks.relation.added").await;
    assert_eq!(
        events.last().unwrap().get::<Value, _>("payload")["id"],
        json!(original.id)
    );
}

#[tokio::test]
async fn graph_link_events_inherit_the_conjunction_of_both_endpoint_acls() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let task = fx.service.create(&cx, create("Public work")).await.unwrap();
    let mut input = create("Restricted target");
    input.visibility = Some(wrapt_tasks_api::TaskVisibility::Restricted);
    let target = fx.service.create(&cx, input).await.unwrap();
    let h = handler(&fx, "tasks.link");
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"op":"add","kind":"about","target":target.key}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    use sqlx::Row;
    let events = fx.events("tasks.task.updated").await;
    assert_eq!(events.len(), 2);
    for event in events {
        assert_eq!(event.get::<Value, _>("acl")["visibility"], "restricted");
    }
    assert_eq!(
        fx.service.get(&cx, &task.key).await.unwrap().visibility,
        wrapt_tasks_api::TaskVisibility::Org
    );
}

#[tokio::test]
async fn entity_patch_validation_is_stale_until_the_reviewer_explicitly_rebases() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let target = fx.service.create(&cx, create("Target")).await.unwrap();
    for kind in ["tasks.update", "tasks.link"] {
        let task = fx.service.create(&cx, create("Work")).await.unwrap();
        let h = handler(&fx, kind);
        let payload = if kind == "tasks.update" {
            json!({"base_version":1,"patch":{"title":"Proposed"},"changes":[]})
        } else {
            json!({"base_version":1,"op":"add","kind":"blocks","target":target.key})
        };
        let mut v = view(&task, &fx.agent_cx(false), kind, payload);
        let moved = fx
            .service
            .update(
                &cx,
                &task.key,
                TaskPatch {
                    priority: Some(wrapt_tasks_api::Priority::Low),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert!(matches!(
            h.validate(&cx, &v, None).await,
            Err(ApplyError::Stale { .. })
        ));
        v.base_version = Some(moved.version);
        assert_eq!(
            h.validate(&cx, &v, None).await.unwrap().version,
            Some(moved.version)
        );
        let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
        assert_eq!(done.version.unwrap().get(), moved.version.get() + 1);
    }
}

#[tokio::test]
async fn update_revert_restores_the_cancellation_reason_and_original_workflow_timestamps() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let h = handler(&fx, "tasks.update");
    for status in [
        wrapt_tasks_api::TaskStatus::Canceled,
        wrapt_tasks_api::TaskStatus::Done,
    ] {
        let mut input = create("Closed work");
        input.status = Some(status);
        if status == wrapt_tasks_api::TaskStatus::Canceled {
            input.cancel_reason = Some(wrapt_tasks_api::CancelReason::Obsolete);
        }
        let task = fx.service.create(&cx, input).await.unwrap();
        let v = view(
            &task,
            &fx.agent_cx(false),
            h.kind(),
            json!({"base_version":1,"patch":{"status":"todo"},"changes":[]}),
        );
        fx.clock.advance(jiff::SignedDuration::from_secs(2));
        let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
        fx.clock.advance(jiff::SignedDuration::from_secs(2));
        h.revert(
            &cx,
            &RevertCall {
                view: &v,
                applied: &done,
                attempt: Attempt(2),
            },
        )
        .await
        .unwrap();
        let restored = fx.service.get(&cx, &task.key).await.unwrap();
        assert_eq!(
            (
                restored.status,
                restored.cancel_reason,
                restored.started_at,
                restored.completed_at,
                restored.canceled_at,
                restored.rank
            ),
            (
                task.status,
                task.cancel_reason,
                task.started_at,
                task.completed_at,
                task.canceled_at,
                task.rank
            )
        );
    }
}

#[tokio::test]
async fn update_revert_survives_another_task_taking_the_old_rank() {
    let fx = Fx::new().await;
    let cx = fx.cx(member(1));
    let h = handler(&fx, "tasks.update");
    let mut input = create("Closed work");
    input.status = Some(wrapt_tasks_api::TaskStatus::Done);
    let task = fx.service.create(&cx, input).await.unwrap();
    let v = view(
        &task,
        &fx.agent_cx(false),
        h.kind(),
        json!({"base_version":1,"patch":{"status":"todo"},"changes":[]}),
    );
    let done = apply(h.as_ref(), &cx, &v, 1).await.unwrap();
    // Another task lands at the top of the column the first one left, on the freed rank.
    let mut other = create("Newer work");
    other.status = Some(wrapt_tasks_api::TaskStatus::Done);
    let other = fx.service.create(&cx, other).await.unwrap();
    assert_eq!(
        other.rank, task.rank,
        "the column was empty, so the rank is reused"
    );
    h.revert(
        &cx,
        &RevertCall {
            view: &v,
            applied: &done,
            attempt: Attempt(2),
        },
    )
    .await
    .unwrap();
    let restored = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(restored.status, task.status);
    assert_ne!(restored.rank, other.rank);
}

/// PJ3 T5 (plan decision 11): Tasks has no `entity_create` proposal (agents suggest tasks; a
/// person accepts), so the project rules for proposals are the update ones: an update or a
/// description proposal acts on the target's own project and never changes or loses it.
#[tokio::test]
async fn update_and_description_proposals_keep_the_targets_project() {
    let fx = Fx::new().await;
    let beta = fx.add_project("beta", "Beta").await;
    let cx = fx.cx(member(1));
    let proposer = fx.agent_cx(false);
    let task = fx
        .service
        .create(
            &cx,
            serde_json::from_value(json!({"title":"Fictional beta work","project":"beta"}))
                .unwrap(),
        )
        .await
        .unwrap();
    for (kind, payload) in [
        (
            "tasks.update",
            json!({"base_version":task.version,"patch":{"title":"Changed in beta"},"changes":[]}),
        ),
        (
            "tasks.edit_description",
            json!({"ops":[{"op":"append","markdown":"\nAddition"}]}),
        ),
    ] {
        let h = handler(&fx, kind);
        let v = view(&task, &proposer, kind, payload);
        apply(h.as_ref(), &cx, &v, 1).await.unwrap();
        let row: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT platform_project_id FROM tasks.task WHERE id = $1")
                .bind(task.id.as_uuid())
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(row, Some(beta), "{kind}");
        let graph: Option<uuid::Uuid> =
            sqlx::query_scalar("SELECT project_id FROM graph.entity WHERE id = $1")
                .bind(task.id.as_uuid())
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
        assert_eq!(graph, Some(beta), "{kind}");
    }
}
