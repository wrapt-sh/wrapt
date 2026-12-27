//! Pure Tasks Inbox contracts and recipient-scoped condition checks.
use crate::support::{Fx, create, member, user};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::{Actor, Ctx};
use wrapt_shell_api::{Channel, ConditionItem, EventView, InboxClass, InboxDraft, Lifecycle};
use wrapt_tasks_api::{AcceptSuggestion, Mode, SourceInput, SuggestionPatch};

fn view(kind: &str, payload: Value) -> EventView {
    EventView {
        event_type: kind.into(),
        schema_version: 1,
        occurred_at: "2026-10-24T12:00:00Z".parse().unwrap(),
        actor: Actor::User { user_id: user(1) },
        subject_ref: "T-12".parse().unwrap(),
        subject_id: Uuid::from_u128(12),
        subject_version: None,
        payload,
        facets: None,
    }
}
fn describe(ev: &EventView) -> Vec<InboxDraft> {
    wrapt_tasks::inbox_describers()
        .into_iter()
        .filter(|(kind, _)| *kind == ev.event_type)
        .flat_map(|(_, d)| d.describe(ev))
        .collect()
}
fn check(ev: &EventView, kind: &str, to: u128, title: &str, dedupe: &str) {
    let drafts = describe(ev);
    assert_eq!(drafts.len(), 1, "{}", ev.event_type);
    let d = &drafts[0];
    assert_eq!(d.type_id, kind);
    assert_eq!(d.recipients, [user(to)]);
    assert_eq!(d.title, title);
    assert!(d.body_md.is_empty());
    assert_eq!(d.subject_ref.as_ref(), Some(&ev.subject_ref));
    assert_eq!(d.dedupe_key.as_deref(), Some(dedupe));
    assert!(!d.test);
}
fn key(kind: &str) -> String {
    format!("{kind}:{}", Uuid::from_u128(12))
}

#[test]
fn assigned_describer_notifies_the_new_assignee_unless_self_assigned() {
    let ev = view(
        "tasks.task.assigned",
        json!({"from":user(3),"to":user(2),"title":"secret content"}),
    );
    check(
        &ev,
        "tasks.assigned",
        2,
        "You were assigned T-12",
        &key("assigned"),
    );
    assert!(describe(&view(&ev.event_type, json!({"from":user(2),"to":user(1)}))).is_empty());
    assert!(describe(&view(&ev.event_type, json!({"from":user(2),"to":null}))).is_empty());
}

fn suggestion_payload() -> Value {
    json!({"number":12,"title":"secret content","type":"dev","status":"suggested","priority":"none","rank":"a0","description_rev":0,"description_bytes":0,"custom":{},"origin_channel":"integration","suggested_by":{"type":"system","user_id":user(1),"component":"fixture"},"assignee_hint":user(2),"owner_hint":user(3)})
}
#[test]
fn suggested_describer_prefers_assignee_hint_then_owner_and_allows_the_actor() {
    let ev = view("tasks.task.suggested", suggestion_payload());
    check(
        &ev,
        "tasks.suggested",
        2,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    let mut payload = ev.payload.clone();
    payload["assignee_hint"] = Value::Null;
    check(
        &view(&ev.event_type, payload.clone()),
        "tasks.suggested",
        3,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    payload["owner_hint"] = json!(user(1));
    check(
        &view(&ev.event_type, payload.clone()),
        "tasks.suggested",
        1,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    payload["owner_hint"] = Value::Null;
    assert!(describe(&view(&ev.event_type, payload)).is_empty());
}
#[test]
fn rerouted_describer_uses_only_the_current_recipient() {
    let ev = view(
        "tasks.task.suggestion_rerouted",
        json!({"previous":user(3),"current":user(2)}),
    );
    check(
        &ev,
        "tasks.suggested",
        2,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    assert!(
        describe(&view(
            &ev.event_type,
            json!({"previous":user(3),"current":null})
        ))
        .is_empty()
    );
    assert!(
        describe(&view(
            &ev.event_type,
            json!({"previous":user(3),"current":user(2),"status":"done"})
        ))
        .is_empty()
    );
    let mut legacy = ev.clone();
    legacy.facets = Some(json!({"status":"done"}).as_object().unwrap().clone());
    assert!(
        describe(&legacy).is_empty(),
        "old routing events carry status in facets"
    );
}
#[test]
fn restored_describer_reopens_only_a_suggestion_with_a_recipient() {
    let ev = view(
        "tasks.task.restored",
        json!({"status":"suggested","assignee_hint":user(2),"owner_hint":user(3)}),
    );
    check(
        &ev,
        "tasks.suggested",
        2,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    check(
        &view(
            &ev.event_type,
            json!({"status":"suggested","owner_hint":user(3)}),
        ),
        "tasks.suggested",
        3,
        "Suggestion T-12 needs triage",
        &key("suggested"),
    );
    assert!(
        describe(&view(
            &ev.event_type,
            json!({"status":"todo","assignee_hint":user(2)})
        ))
        .is_empty()
    );
    assert!(describe(&view(&ev.event_type, json!({"status":"suggested"}))).is_empty());
}
#[test]
fn reminder_describer_uses_the_payload_recipient() {
    check(
        &view(
            "tasks.task.suggestion_reminder_due",
            json!({"recipient":user(2)}),
        ),
        "tasks.suggestion_reminder",
        2,
        "Reminder to triage T-12",
        &key("suggestion_reminder"),
    );
    assert!(
        describe(&view(
            "tasks.task.suggestion_reminder_due",
            json!({"recipient":null})
        ))
        .is_empty()
    );
}
#[test]
fn escalation_describer_uses_the_payload_recipient() {
    check(
        &view(
            "tasks.task.suggestion_escalation_due",
            json!({"recipient":user(3)}),
        ),
        "tasks.suggestion_escalation",
        3,
        "Suggestion T-12 needs attention",
        &key("suggestion_escalation"),
    );
    assert!(
        describe(&view(
            "tasks.task.suggestion_escalation_due",
            json!({"recipient":null})
        ))
        .is_empty()
    );
}
#[test]
fn due_soon_describer_targets_the_assignee_and_dedupes_per_date() {
    check(
        &view(
            "tasks.task.due_soon",
            json!({"assignee_id":user(2),"due_date":"2026-10-25"}),
        ),
        "tasks.due_soon",
        2,
        "T-12 is due soon",
        &format!("{}:2026-10-25", key("due_soon")),
    );
}
#[test]
fn overdue_describer_targets_the_assignee_and_dedupes_per_date() {
    check(
        &view(
            "tasks.task.overdue",
            json!({"assignee_id":user(2),"due_date":"2026-10-23"}),
        ),
        "tasks.overdue",
        2,
        "T-12 is overdue",
        &format!("{}:2026-10-23", key("overdue")),
    );
}
#[test]
fn mention_describer_accepts_only_tasks_description_mentions_of_someone_else() {
    let ev = view(
        "graph.user.mentioned",
        json!({"user_id":user(2),"field":"description"}),
    );
    check(
        &ev,
        "tasks.mentioned",
        2,
        "You were mentioned in T-12",
        &key("mentioned"),
    );
    assert!(
        describe(&view(
            &ev.event_type,
            json!({"user_id":user(1),"field":"description"})
        ))
        .is_empty()
    );
    assert!(
        describe(&view(
            &ev.event_type,
            json!({"user_id":user(2),"field":"comment:123"})
        ))
        .is_empty()
    );
    assert!(
        describe(&EventView {
            subject_ref: "N-1".parse().unwrap(),
            ..ev
        })
        .is_empty()
    );
}
#[test]
fn every_describer_ignores_malformed_payloads_and_other_prefixes() {
    let expected = [
        "tasks.task.assigned",
        "tasks.task.suggested",
        "tasks.task.suggestion_rerouted",
        "tasks.task.restored",
        "tasks.task.suggestion_reminder_due",
        "tasks.task.suggestion_escalation_due",
        "tasks.task.due_soon",
        "tasks.task.overdue",
        "tasks.code_link.state_changed",
        "graph.user.mentioned",
    ];
    let entries = wrapt_tasks::inbox_describers();
    assert_eq!(
        entries.iter().map(|(k, _)| *k).collect::<Vec<_>>(),
        expected
    );
    for (kind, d) in entries {
        assert!(
            d.describe(&view(kind, json!({"unrecognized":"secret"})))
                .is_empty(),
            "{kind}"
        );
        assert!(
            d.describe(&EventView {
                subject_ref: "N-1".parse().unwrap(),
                ..view(kind, suggestion_payload())
            })
            .is_empty(),
            "{kind}"
        );
    }
}
#[test]
fn inbox_specs_pin_classes_lifecycles_channels_and_resolution_events() {
    let specs = wrapt_tasks::inbox_types();
    assert_eq!(specs.len(), 8);
    let suggestion_resolve = [
        "tasks.task.suggestion_accepted",
        "tasks.task.suggestion_dismissed",
        "tasks.task.deleted",
        "tasks.task.suggestion_rerouted",
    ];
    let checks = wrapt_tasks::condition_checks(wrapt_tasks::LateTasks::new());
    assert_eq!(checks.len(), 6);
    for s in specs {
        let event = ["tasks.assigned", "tasks.mentioned"].contains(&s.id);
        assert_eq!(
            s.lifecycle,
            if event {
                Lifecycle::Event
            } else {
                Lifecycle::Condition
            }
        );
        assert_eq!(s.done_allowed, event);
        assert_eq!(
            s.class,
            match s.id {
                "tasks.assigned" => InboxClass::Assignment,
                "tasks.mentioned" => InboxClass::Mention,
                "tasks.due_soon" | "tasks.overdue" => InboxClass::Alert,
                _ => InboxClass::ActionItem,
            }
        );
        assert_eq!(
            s.default_channels,
            if event {
                &[Channel::InApp, Channel::EmailImmediate][..]
            } else {
                &[Channel::InApp][..]
            }
        );
        assert_eq!(
            s.resolve_on,
            match s.id {
                "tasks.assigned" | "tasks.mentioned" => &[][..],
                "tasks.due_soon" => &["tasks.task.due_cleared", "tasks.task.overdue"][..],
                "tasks.overdue" => &["tasks.task.due_cleared"][..],
                "tasks.pr_closed_unmerged" => &[
                    "tasks.task.status_changed",
                    "tasks.task.archived",
                    "tasks.task.deleted",
                    "tasks.code_link.attention_cleared",
                ][..],
                _ => &suggestion_resolve[..],
            }
        );
        assert!(s.rate_limit_per_hour > 0);
        assert_eq!(checks.iter().any(|(kind, _)| *kind == s.id), !event);
    }
}

fn item(kind: &str, key: &str, id: Uuid, date: Option<&str>) -> ConditionItem {
    ConditionItem {
        type_id: kind.into(),
        subject_ref: Some(key.parse().unwrap()),
        source_ref: None,
        dedupe_key: Some(format!(
            "{}:{id}{}",
            kind.strip_prefix("tasks.").unwrap(),
            date.map(|d| format!(":{d}")).unwrap_or_default()
        )),
    }
}
#[tokio::test]
async fn suggestion_conditions_follow_routing_and_recipient_visibility_without_the_module_gate() {
    let fx = Fx::new().await;
    let late = wrapt_tasks::LateTasks::new();
    let checks = wrapt_tasks::condition_checks(late.clone());
    let kind = "tasks.suggested";
    let mut input = create("Fictional condition");
    input.mode = Some(Mode::Suggest);
    input.assignee_hint = Some(user(2));
    input.source = Some(SourceInput {
        reference: fx
            .service
            .create(&fx.cx(member(1)), create("Fictional source"))
            .await
            .unwrap()
            .key,
        anchor: None,
        meta: None,
        excerpt: None,
        owner: Some(user(1)),
    });
    let producer = Ctx::system("tasks.tests.producer", fx.clock.clone());
    let task = fx.service.create(&producer, input).await.unwrap();
    let condition = item(kind, &task.key, task.id.as_uuid(), None);
    let check = &checks.iter().find(|(k, _)| *k == kind).unwrap().1;
    assert!(check.still_true(&fx.cx(member(2)), &condition).await);
    assert!(late.set(fx.deps.clone()));
    assert!(check.still_true(&fx.cx(member(2)), &condition).await);
    assert!(!check.still_true(&fx.cx(member(1)), &condition).await);
    let reminder = &checks
        .iter()
        .find(|(k, _)| *k == "tasks.suggestion_reminder")
        .unwrap()
        .1;
    let escalation = &checks
        .iter()
        .find(|(k, _)| *k == "tasks.suggestion_escalation")
        .unwrap()
        .1;
    assert!(
        reminder
            .still_true(
                &fx.cx(member(2)),
                &ConditionItem {
                    type_id: "tasks.suggestion_reminder".into(),
                    ..condition.clone()
                }
            )
            .await
    );
    assert!(
        escalation
            .still_true(
                &fx.cx(member(1)),
                &ConditionItem {
                    type_id: "tasks.suggestion_escalation".into(),
                    ..condition.clone()
                }
            )
            .await
    );
    assert!(
        !escalation
            .still_true(
                &fx.cx(member(2)),
                &ConditionItem {
                    type_id: "tasks.suggestion_escalation".into(),
                    ..condition.clone()
                }
            )
            .await
    );
    fx.gate(false).await;
    assert!(check.still_true(&fx.cx(member(2)), &condition).await);
    fx.gate(true).await;
    fx.service
        .update_suggestion(
            &producer,
            &task.key,
            SuggestionPatch {
                assignee_hint: Some(Some(user(1))),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(!check.still_true(&fx.cx(member(2)), &condition).await);
    assert!(check.still_true(&fx.cx(member(1)), &condition).await);
    fx.service
        .accept(
            &fx.cx(member(1)),
            &task.key,
            AcceptSuggestion::default(),
            None,
        )
        .await
        .unwrap();
    for (_, c) in &checks[..3] {
        assert!(!c.still_true(&fx.cx(member(1)), &condition).await);
    }
}

#[tokio::test]
async fn due_conditions_use_the_assignees_local_date_and_the_notices_original_date() {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-25T00:30:00Z".parse().unwrap());
    sqlx::query("UPDATE identity.\"user\" SET timezone='America/Los_Angeles' WHERE id=$1")
        .bind(user(2).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut input = create("Fictional local due date");
    input.assignee_id = Some(user(2));
    input.due_date = Some("2026-10-24".parse().unwrap());
    let task = fx.service.create(&fx.cx(member(1)), input).await.unwrap();
    let late = wrapt_tasks::LateTasks::new();
    late.set(fx.deps.clone());
    let checks = wrapt_tasks::condition_checks(late);
    let soon = &checks
        .iter()
        .find(|(k, _)| *k == "tasks.due_soon")
        .unwrap()
        .1;
    let overdue = &checks
        .iter()
        .find(|(k, _)| *k == "tasks.overdue")
        .unwrap()
        .1;
    let notice = item(
        "tasks.due_soon",
        &task.key,
        task.id.as_uuid(),
        Some("2026-10-24"),
    );
    assert!(soon.still_true(&fx.cx(member(2)), &notice).await);
    assert!(
        !overdue
            .still_true(
                &fx.cx(member(2)),
                &ConditionItem {
                    type_id: "tasks.overdue".into(),
                    dedupe_key: Some(format!("overdue:{}:2026-10-24", task.id)),
                    ..notice.clone()
                }
            )
            .await
    );
    assert!(!soon.still_true(&fx.cx(member(1)), &notice).await);
    fx.clock.set("2026-10-25T08:30:00Z".parse().unwrap());
    assert!(!soon.still_true(&fx.cx(member(2)), &notice).await);
    let overdue_notice = ConditionItem {
        type_id: "tasks.overdue".into(),
        dedupe_key: Some(format!("overdue:{}:2026-10-24", task.id)),
        ..notice.clone()
    };
    assert!(overdue.still_true(&fx.cx(member(2)), &overdue_notice).await);
    fx.service
        .update(
            &fx.cx(member(1)),
            &task.key,
            serde_json::from_value(json!({"due_date":"2026-10-23"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    assert!(!overdue.still_true(&fx.cx(member(2)), &overdue_notice).await);
    fx.service
        .delete(&fx.cx(member(1)), &task.key, None)
        .await
        .unwrap();
    assert!(!soon.still_true(&fx.cx(member(2)), &notice).await);
}

#[tokio::test]
async fn condition_checks_preserve_work_during_wiring_or_store_failures() {
    let fx = Fx::new().await;
    let task = fx
        .service
        .create(&fx.cx(member(1)), create("Fictional unavailable store"))
        .await
        .unwrap();
    let late = wrapt_tasks::LateTasks::new();
    let check = wrapt_tasks::condition_checks(late.clone())
        .into_iter()
        .find(|(kind, _)| *kind == "tasks.suggested")
        .unwrap()
        .1;
    let notice = item("tasks.suggested", &task.key, task.id.as_uuid(), None);
    assert!(
        check.still_true(&fx.cx(member(1)), &notice).await,
        "unfilled wiring must not permanently resolve work"
    );
    late.set(fx.deps.clone());
    assert!(
        !check.still_true(&fx.cx(member(1)), &notice).await,
        "a known regular task does end the suggestion condition"
    );
    fx.deps.db.pool().close().await;
    assert!(
        check.still_true(&fx.cx(member(1)), &notice).await,
        "an unavailable store cannot confirm a cleared condition"
    );
}

#[tokio::test]
async fn due_condition_checks_follow_zone_overrides_and_preserve_work_on_zone_failure() {
    let fx = Fx::new().await;
    fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    let mut input = create("Fictional preference-local due date");
    input.assignee_id = Some(user(2));
    input.due_date = Some("2026-10-24".parse().unwrap());
    let task = fx.service.create(&fx.cx(member(1)), input).await.unwrap();
    let late = wrapt_tasks::LateTasks::new();
    late.set(fx.deps.clone());
    let checks = wrapt_tasks::condition_checks(late);
    let check = |kind| &checks.iter().find(|(k, _)| *k == kind).unwrap().1;
    let soon = item(
        "tasks.due_soon",
        &task.key,
        task.id.as_uuid(),
        Some("2026-10-24"),
    );
    let overdue = item(
        "tasks.overdue",
        &task.key,
        task.id.as_uuid(),
        Some("2026-10-24"),
    );
    let cx = fx.cx(member(2));
    assert!(check("tasks.due_soon").still_true(&cx, &soon).await);
    assert!(!check("tasks.overdue").still_true(&cx, &overdue).await);

    fx.zones.set(user(2), "Pacific/Kiritimati");
    assert!(!check("tasks.due_soon").still_true(&cx, &soon).await);
    assert!(check("tasks.overdue").still_true(&cx, &overdue).await);
    fx.zones.set(user(2), "UTC");
    assert!(check("tasks.due_soon").still_true(&cx, &soon).await);
    assert!(!check("tasks.overdue").still_true(&cx, &overdue).await);

    fx.zones.fail(user(2));
    assert!(check("tasks.due_soon").still_true(&cx, &soon).await);
    assert!(check("tasks.overdue").still_true(&cx, &overdue).await);
}
