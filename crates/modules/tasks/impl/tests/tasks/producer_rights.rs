//! Producer-only patches end after a person's edit; privacy operations remain available.
use crate::support::{Fx, create, http::Api, member, user};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_core::Ctx;
use wrapt_tasks_api::*;
fn suggest(title: &str) -> CreateTask {
    let mut i = create(title);
    i.mode = Some(Mode::Suggest);
    i
}
fn patch(v: Value) -> SuggestionPatch {
    serde_json::from_value(v).unwrap()
}

#[tokio::test]
async fn person_edit_blocks_producer_description_command_without_writing_history() {
    let api = Api::new().await;
    let producer = Ctx::system("meetings", api.fx.clock.clone());
    let task = api
        .fx
        .service
        .create(&producer, suggest("Description ownership"))
        .await
        .unwrap();
    let person_edit = api
        .patch("tok-bob", &task.key, &[], json!({"priority":"high"}))
        .await;
    assert_eq!(person_edit.status, 200);
    assert_eq!(person_edit.body["suggestion"]["edited_by_person"], true);
    let current = api.fx.service.get(&producer, &task.key).await.unwrap();
    let history_before: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.description_history WHERE task_id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();

    let result = api
        .fx
        .service
        .edit_description(
            &producer,
            &task.key,
            EditDescription {
                base_rev: current.description_rev,
                markdown: "Producer replacement".into(),
            },
            Some(current.version),
        )
        .await;
    assert_eq!(result.err(), Some(TasksError::SuggestionEdited));
    let after = api.fx.service.get(&producer, &task.key).await.unwrap();
    assert_eq!(after.description_md, current.description_md);
    assert_eq!(after.description_rev, current.description_rev);
    assert_eq!(after.version, current.version);
    let history_after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks.description_history WHERE task_id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(history_after, history_before);
    let person = api
        .call(
            "tok-bob",
            "POST",
            "/api/v1/tasks/{key}:editDescription",
            &format!("/api/v1/tasks/{}:editDescription", task.key),
            &[],
            Some(json!({"base_rev":current.description_rev,"markdown":"Person replacement"})),
        )
        .await;
    assert_eq!(person.status, 200, "{}", person.body);
    assert_eq!(person.body["description_md"], "Person replacement");
    assert_eq!(person.body["description_rev"], current.description_rev + 1);
}

#[tokio::test]
async fn producer_patch_updates_text_hints_due_custom_and_source_without_assigning() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let source = fx
        .service
        .create(&fx.cx(member(1)), create("Source"))
        .await
        .unwrap();
    let mut input = suggest("Initial");
    input.source = Some(
        serde_json::from_value(json!({"ref":source.key,"anchor":"@01:40","owner":user(1)}))
            .unwrap(),
    );
    let task = fx.service.create(&cx, input).await.unwrap();
    let changed=fx.service.update_suggestion(&cx,&task.key,patch(json!({"title":"Reprocessed","description_md":"Fictional revision","due_date":"2026-11-01","priority":"high","custom":{"kind":"bug"},"assignee_hint":user(2),"owner_hint":user(4),"source":{"anchor":"#block_2","meta":{"next_action":"follow_up"},"excerpt":"Fictional excerpt"}})),Some(task.version)).await.unwrap();
    assert_eq!(changed.title, "Reprocessed");
    assert_eq!(changed.description_md, "Fictional revision");
    assert_eq!(changed.description_rev, 1);
    assert_eq!(changed.due_date, Some("2026-11-01".parse().unwrap()));
    assert_eq!(changed.priority, Priority::High);
    assert_eq!(changed.custom["kind"], "bug");
    assert!(changed.assignee_id.is_none());
    let s = changed.suggestion.unwrap();
    assert_eq!(s.assignee_hint, Some(user(2)));
    assert_eq!(s.owner_hint, Some(user(4)));
    assert!(!s.edited_by_person);
    let history: String = sqlx::query_scalar(
        "SELECT markdown FROM tasks.description_history WHERE task_id=$1 AND rev=0",
    )
    .bind(task.id.as_uuid())
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(history, task.description_md);
    let links: Vec<String> = sqlx::query_scalar(
        "SELECT anchor_key FROM graph.link WHERE from_id=$1 AND kind='created_from'",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(links, vec!["f:block_2"]);
    let events = fx.events("tasks.task.suggestion_rerouted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload"),
        json!({"previous":user(1),"current":user(2),"status":"suggested"})
    );
    let updates = fx.events("tasks.task.updated").await;
    let changes: Value = updates[0].get("payload");
    assert_eq!(
        changes["changes"]["description"],
        json!({"from_rev":0,"to_rev":1})
    );
    assert!(!changes.to_string().contains("Fictional revision"));
    fx.service
        .dismiss(
            &cx,
            &task.key,
            DismissSuggestion {
                reason: CancelReason::Superseded,
                merged_into: None,
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn person_edit_blocks_both_producer_patch_paths_and_withdrawal_but_keeps_privacy() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let person = fx.cx(member(1));
    let source = fx.service.create(&person, create("Source")).await.unwrap();
    let mut input = suggest("Initial");
    input.source = Some(
        serde_json::from_value(json!({"ref":source.key,"excerpt":"Fictional excerpt"})).unwrap(),
    );
    let task = fx.service.create(&cx, input).await.unwrap();
    let edited = fx
        .service
        .update(
            &person,
            &task.key,
            serde_json::from_value(json!({"title":"Person edit"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(edited.suggestion.unwrap().edited_by_person);
    assert_eq!(
        fx.service
            .update_suggestion(&cx, &task.key, patch(json!({"title":"Refused"})), None)
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    assert_eq!(
        fx.service
            .update(
                &cx,
                &task.key,
                TaskPatch {
                    title: Some("Refused bypass".into()),
                    ..Default::default()
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    assert_eq!(
        fx.service
            .dismiss(
                &cx,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    let accepted = fx
        .service
        .accept(&person, &task.key, AcceptSuggestion::default(), None)
        .await
        .unwrap();
    assert_eq!(accepted.status, TaskStatus::Todo);
    let narrowed = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(narrowed.principals, vec![user(1).as_uuid()]);
    assert!(
        fx.service
            .clear_source_excerpt(&cx, &task.key, None)
            .await
            .unwrap()
            .source
            .unwrap()
            .excerpt
            .is_none()
    );
}

#[tokio::test]
async fn producer_hints_validate_active_readers_and_restricted_source_excerpt_is_refused() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let mut input = create("Restricted source");
    input.visibility = Some(TaskVisibility::Restricted);
    let source = fx.service.create(&fx.cx(member(1)), input).await.unwrap();
    let mut input = suggest("Restricted suggestion");
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    let task = fx.service.create(&cx, input).await.unwrap();
    for (body, ptr) in [
        (json!({"assignee_hint":user(2)}), "/assignee_hint"),
        (json!({"owner_hint":user(99)}), "/owner_hint"),
        (json!({"source":{"excerpt":"Refused"}}), "/source/excerpt"),
    ] {
        let error = fx
            .service
            .update_suggestion(&cx, &task.key, patch(body), None)
            .await
            .unwrap_err();
        let TasksError::Invalid(errors) = error else {
            panic!("{error:?}")
        };
        assert_eq!(errors[0].pointer, ptr);
    }
    let changed = fx
        .service
        .update_suggestion(
            &cx,
            &task.key,
            patch(json!({"assignee_hint":user(1)})),
            None,
        )
        .await
        .unwrap();
    assert_eq!(changed.suggestion.unwrap().assignee_hint, Some(user(1)));
    sqlx::query("UPDATE identity.\"user\" SET status='suspended' WHERE id=$1")
        .bind(user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        fx.service
            .update_suggestion(&cx, &task.key, patch(json!({"owner_hint":user(1)})), None)
            .await,
        Err(TasksError::Invalid(_))
    ));
}

#[tokio::test]
async fn rest_routes_producer_fields_and_refuses_them_from_other_people() {
    let api = Api::new().await;
    let task = api
        .create("tok-ann", json!({"title":"Suggested","mode":"suggest"}))
        .await;
    assert_eq!(task.status, 201);
    for field in ["assignee_hint", "owner_hint", "description_md"] {
        let body = if field == "description_md" {
            json!({field:"Producer text"})
        } else {
            json!({field:user(2)})
        };
        let r = api.patch("tok-bob", "T-1", &[], body).await;
        assert_eq!(r.status, 422, "{}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], format!("/{field}"));
    }
    let r = api
        .patch(
            "tok-ann",
            "T-1",
            &[],
            json!({"assignee_hint":user(2),"description_md":"Producer text"}),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["suggestion"]["assignee_hint"], json!(user(2)));
    assert!(r.body["assignee_id"].is_null());
    for body in [
        json!({"assignee_id":user(2)}),
        json!({"labels":["Not a producer field"]}),
        json!({"type":"infra"}),
    ] {
        assert_eq!(api.patch("tok-ann", "T-1", &[], body).await.status, 422);
    }
    let r = api
        .patch("tok-bob", "T-1", &[], json!({"priority":"high"}))
        .await;
    assert_eq!(r.status, 200);
    assert_eq!(r.body["suggestion"]["edited_by_person"], true);
    let r = api
        .patch("tok-ann", "T-1", &[], json!({"title":"Too late"}))
        .await;
    assert_eq!((r.status, r.code()), (409, "suggestion_edited"));
}

#[tokio::test]
async fn every_person_content_write_marks_suggestions_including_relations_and_labels() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let person = fx.cx(member(1));
    let target = fx
        .service
        .create(&person, create("Relation target"))
        .await
        .unwrap();
    for op in [
        "patch",
        "description",
        "relation_add",
        "relation_remove",
        "labels",
        "visibility",
        "archive",
    ] {
        let task = fx.service.create(&cx, suggest(op)).await.unwrap();
        let relation = if op == "relation_remove" {
            Some(
                fx.service
                    .add_relation(
                        &cx,
                        &task.key,
                        NewRelation {
                            kind: RelationKind::RelatesTo,
                            target: target.key.clone(),
                        },
                        None,
                    )
                    .await
                    .unwrap(),
            )
        } else {
            None
        };
        match op {
            "patch" => {
                fx.service
                    .update(
                        &person,
                        &task.key,
                        TaskPatch {
                            title: Some("Edited".into()),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            "description" => {
                fx.service
                    .edit_description(
                        &person,
                        &task.key,
                        EditDescription {
                            base_rev: 0,
                            markdown: "Person text".into(),
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            "relation_add" => {
                fx.service
                    .add_relation(
                        &person,
                        &task.key,
                        NewRelation {
                            kind: RelationKind::Blocks,
                            target: target.key.clone(),
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            "relation_remove" => {
                fx.service
                    .remove_relation(&person, &task.key, relation.unwrap().id, None)
                    .await
                    .unwrap();
            }
            "labels" => {
                fx.service
                    .update(
                        &person,
                        &task.key,
                        TaskPatch {
                            labels: Some(vec!["Fictional".into()]),
                            ..Default::default()
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            "visibility" => {
                fx.service
                    .set_visibility(
                        &person,
                        &task.key,
                        SetVisibility {
                            visibility: TaskVisibility::Restricted,
                            principals: vec![user(1).as_uuid()],
                            data_class: None,
                        },
                        None,
                    )
                    .await
                    .unwrap();
            }
            _ => {
                fx.service.archive(&person, &task.key, None).await.unwrap();
            }
        }
        assert!(
            fx.service
                .get(&cx, &task.key)
                .await
                .unwrap()
                .suggestion
                .unwrap()
                .edited_by_person,
            "{op}"
        );
    }
}

#[tokio::test]
async fn admin_producer_anchor_replacements_keep_one_created_from_edge() {
    let fx = Fx::new().await;
    let producer = Ctx::system("meetings", fx.clock.clone());
    let source = fx
        .service
        .create(&fx.cx(member(1)), create("Source"))
        .await
        .unwrap();
    let mut input = suggest("Admin-managed suggestion");
    input.source = Some(serde_json::from_value(json!({"ref":source.key})).unwrap());
    let task = fx.service.create(&producer, input).await.unwrap();
    let admin = fx.cx(crate::support::admin(1));
    for anchor in ["#first", "#second"] {
        fx.service
            .update_suggestion(
                &admin,
                &task.key,
                patch(json!({"source":{"anchor":anchor}})),
                None,
            )
            .await
            .unwrap();
    }
    let links: Vec<String> = sqlx::query_scalar(
        "SELECT anchor_key FROM graph.link WHERE from_id=$1 AND kind='created_from'",
    )
    .bind(task.id.as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(links, vec!["f:second"]);
}

#[tokio::test]
async fn privacy_hint_drop_emits_rerouting_even_when_the_current_recipient_stays_the_same() {
    let fx = Fx::new().await;
    let producer = Ctx::system("meetings", fx.clock.clone());
    let source = fx
        .service
        .create(&fx.cx(member(1)), create("Source"))
        .await
        .unwrap();
    let mut input = suggest("Two routing hints");
    input.assignee_hint = Some(user(1));
    input.source = Some(serde_json::from_value(json!({"ref":source.key,"owner":user(2)})).unwrap());
    let task = fx.service.create(&producer, input).await.unwrap();
    let changed = fx
        .service
        .set_visibility(
            &producer,
            &task.key,
            SetVisibility {
                visibility: TaskVisibility::Restricted,
                principals: vec![user(1).as_uuid()],
                data_class: None,
            },
            None,
        )
        .await
        .unwrap();
    assert!(changed.suggestion.unwrap().owner_hint.is_none());
    let events = fx.events("tasks.task.suggestion_rerouted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload"),
        json!({"previous":user(1),"current":user(1),"status":"suggested"})
    );
}

fn restrict(class: Option<&str>, principals: &[uuid::Uuid]) -> SetVisibility {
    serde_json::from_value(json!({
        "visibility":"restricted","principals":principals,"data_class":class
    }))
    .unwrap()
}

async fn graph_class(fx: &Fx, id: uuid::Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT data_class FROM graph.entity WHERE id=$1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn producer_sets_keeps_but_never_changes_or_drops_a_data_class_and_graph_follows() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let task = fx
        .service
        .create(&cx, suggest("Private follow-up"))
        .await
        .unwrap();
    assert_eq!(graph_class(&fx, task.id.as_uuid()).await, None);

    let set = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            restrict(Some("recordings.private"), &[user(1).as_uuid()]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(set.data_class.as_deref(), Some("recordings.private"));
    assert_eq!(
        graph_class(&fx, task.id.as_uuid()).await.as_deref(),
        Some("recordings.private")
    );

    let kept = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            restrict(Some("recordings.private"), &[user(1).as_uuid()]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(kept.data_class.as_deref(), Some("recordings.private"));

    // Changing a class is refused.
    let error = fx
        .service
        .set_visibility(
            &cx,
            &task.key,
            restrict(Some("crm.pii"), &[user(1).as_uuid()]),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(error, TasksError::Forbidden);
    // Leaving the field out cannot drop the class: absent means unchanged.
    let unchanged = fx
        .service
        .set_visibility(&cx, &task.key, restrict(None, &[user(1).as_uuid()]), None)
        .await
        .unwrap();
    assert_eq!(unchanged.data_class.as_deref(), Some("recordings.private"));
    let after = fx.service.get(&cx, &task.key).await.unwrap();
    assert_eq!(after.data_class.as_deref(), Some("recordings.private"));
    assert_eq!(
        graph_class(&fx, task.id.as_uuid()).await.as_deref(),
        Some("recordings.private")
    );
}

#[tokio::test]
async fn producer_rejects_an_unknown_data_class() {
    let fx = Fx::new().await;
    let cx = Ctx::system("meetings", fx.clock.clone());
    let task = fx
        .service
        .create(&cx, suggest("Unknown class"))
        .await
        .unwrap();
    let error = fx
        .service
        .set_visibility(&cx, &task.key, restrict(Some("not.a.class"), &[]), None)
        .await
        .unwrap_err();
    assert!(matches!(error, TasksError::Invalid(_)), "{error:?}");
}

#[tokio::test]
async fn administrator_patch_marks_a_suggestion_edited_and_blocks_producer_overwrite() {
    let fx = Fx::new().await;
    let producer = Ctx::system("meetings", fx.clock.clone());
    let admin = fx.cx(crate::support::admin(1));
    let task = fx
        .service
        .create(&producer, suggest("Initial"))
        .await
        .unwrap();
    let edited = fx
        .service
        .update(
            &admin,
            &task.key,
            serde_json::from_value(json!({"title":"Admin correction"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert_eq!(edited.title, "Admin correction");
    assert!(edited.suggestion.unwrap().edited_by_person);
    assert_eq!(
        fx.service
            .update_suggestion(
                &producer,
                &task.key,
                patch(json!({"title":"Overwrite"})),
                None
            )
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    assert_eq!(
        fx.service
            .dismiss(
                &producer,
                &task.key,
                DismissSuggestion {
                    reason: CancelReason::Superseded,
                    merged_into: None
                },
                None
            )
            .await
            .unwrap_err(),
        TasksError::SuggestionEdited
    );
    let kept = fx.service.get(&admin, &task.key).await.unwrap();
    assert_eq!(kept.title, "Admin correction");
    assert_eq!(kept.status, TaskStatus::Suggested);
}

#[tokio::test]
async fn accepted_suggestion_cancels_with_the_ordinary_reasons() {
    for reason in [CancelReason::WontDo, CancelReason::Obsolete] {
        let fx = Fx::new().await;
        let producer = Ctx::system("meetings", fx.clock.clone());
        let person = fx.cx(member(1));
        let task = fx
            .service
            .create(&producer, suggest("Meeting item"))
            .await
            .unwrap();
        fx.service
            .accept(&person, &task.key, AcceptSuggestion::default(), None)
            .await
            .unwrap();
        let canceled = fx
            .service
            .update(
                &person,
                &task.key,
                TaskPatch {
                    status: Some(TaskStatus::Canceled),
                    cancel_reason: Some(Some(reason)),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        assert_eq!(canceled.status, TaskStatus::Canceled);
        assert_eq!(canceled.cancel_reason, Some(reason));
    }
}

#[tokio::test]
async fn administrator_description_saves_repeat_and_duplicate_dismissals_keep_suggestion_reasons() {
    let fx = Fx::new().await;
    let producer = Ctx::system("meetings", fx.clock.clone());
    let admin = fx.cx(crate::support::admin(1));
    let task = fx
        .service
        .create(&producer, suggest("Admin description"))
        .await
        .unwrap();
    let mut current = fx.service.get(&admin, &task.key).await.unwrap();
    for text in ["First", "Second"] {
        current = fx
            .service
            .edit_description(
                &admin,
                &task.key,
                EditDescription {
                    base_rev: current.description_rev,
                    markdown: text.into(),
                },
                Some(current.version),
            )
            .await
            .unwrap();
    }
    let dismissed = fx
        .service
        .dismiss(
            &admin,
            &task.key,
            DismissSuggestion {
                reason: CancelReason::Duplicate,
                merged_into: None,
            },
            None,
        )
        .await
        .unwrap();
    let refused = fx
        .service
        .update(
            &admin,
            &task.key,
            TaskPatch {
                cancel_reason: Some(Some(CancelReason::WontDo)),
                ..Default::default()
            },
            Some(dismissed.version),
        )
        .await;
    assert!(refused.is_err());
    let back = fx
        .service
        .update(
            &admin,
            &task.key,
            TaskPatch {
                cancel_reason: Some(Some(CancelReason::Dismissed)),
                ..Default::default()
            },
            Some(dismissed.version),
        )
        .await
        .unwrap();
    assert_eq!(back.cancel_reason, Some(CancelReason::Dismissed));
}
