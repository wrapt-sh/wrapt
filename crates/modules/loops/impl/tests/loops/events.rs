//! The `event` trigger kind (CM5 A, LOOP-FR-16): the consumer `loops.events` starts one run per
//! matching loop and event.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_db::{Schema, Tx};
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventFilter, EventSpec, Events, ModuleEvents, Subject,
};
use wrapt_loops::{LateEventTriggers, SCHEMA};
use wrapt_loops_api::{ConcurrencyDecl, ConcurrencyMode, LoopDefinition, PauseLoop, TriggerKind};
use wrapt_tasks_api::SuggestionAcceptedV1;

use super::support::{Fx, digest_def, member, on_event};

const TYPE: &str = "tasks.task.suggestion_accepted";

/// An event registry with the loops events, one platform event type tests can emit and the
/// `loops.events` consumer bound to the fixture's deps.
fn registry(f: &Fx) -> Events {
    let late = LateEventTriggers::new();
    late.bind(f.deps.clone());
    let mut spec = wrapt_loops::event_trigger_consumer(&late);
    spec.backoff = wrapt_events::Backoff {
        initial: std::time::Duration::from_millis(1),
        max: std::time::Duration::from_millis(1),
    };
    Events::builder()
        .module(wrapt_graph::events::module_events())
        .module(wrapt_loops::module_events())
        .module(ModuleEvents {
            schema: Schema::new("tasks"),
            module: "tasks",
            emitter: Emitter::Platform,
            events: vec![EventSpec::new(TYPE).version::<SuggestionAcceptedV1>(1)],
            describer: None,
        })
        .consumer(spec)
        .build()
        .unwrap()
}

/// A graph entity the events are about; `acl` empty means organisation-wide.
async fn entity(f: &Fx, visibility: &str, acl: &[Uuid]) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
         acl_principals) VALUES ($1, $2, 'tasks', 'task', 'Fictional task', $3, $4)",
    )
    .bind(id)
    .bind(format!("ev:{id}"))
    .bind(visibility)
    .bind(acl)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn emit(f: &Fx, events: &Events, subject: &str, status: &str) {
    let id = entity(f, "org", &[]).await;
    emit_about(f, events, subject, id, status).await;
}

async fn emit_about(f: &Fx, events: &Events, subject: &str, id: Uuid, status: &str) {
    let cx = f.cx(member(2));
    let mut tx = Tx::begin(f.test.db(), SCHEMA, &cx).await.unwrap();
    let reference: Ref = subject.parse().unwrap();
    let draft = EventDraft::new(
        TYPE,
        Subject {
            reference,
            id,
            version: None,
        },
        &json!({"status": status, "assignee_id": null}),
        AclSnapshot::org(),
    )
    .unwrap();
    events.emit_platform(&mut tx, draft).await.unwrap();
    tx.commit().await.unwrap();
}

async fn drain(f: &Fx, events: &Events) -> wrapt_testkit::events::DrainReport {
    wrapt_testkit::events::drain(events, f.test.db())
        .await
        .unwrap()
}

fn event_def(status: &str) -> LoopDefinition {
    LoopDefinition {
        triggers: vec![on_event(&[TYPE], &[("status", json!(status))])],
        ..digest_def()
    }
}

/// A published loop with an event trigger.
async fn listening(f: &Fx, def: LoopDefinition) -> String {
    // Only an admin starts a loop on events.
    let cx = f.admin_cx();
    let key = f
        .create_as(&cx, "Fictional listener", def)
        .await
        .unwrap()
        .loop_
        .key;
    f.publish_as(&cx, &key).await.unwrap();
    key
}

type RunLine = (String, Option<String>, String, String, Option<Value>);

/// `(status, skip_reason, trigger_kind, trigger_key, trigger_context)` of the loop's runs.
async fn runs(f: &Fx, key: &str) -> Vec<RunLine> {
    sqlx::query(
        "SELECT r.status, r.skip_reason, r.trigger_kind, r.trigger_key, r.trigger_context
         FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 ORDER BY r.number",
    )
    .bind(super::support::runs::number(key))
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get("status"),
            r.get("skip_reason"),
            r.get("trigger_kind"),
            r.get("trigger_key"),
            r.get("trigger_context"),
        )
    })
    .collect()
}

#[tokio::test]
async fn only_an_admin_can_start_a_loop_on_events() {
    let f = Fx::new().await;
    let err = f
        .create_as(&f.cx(member(1)), "Fictional member", event_def("todo"))
        .await
        .unwrap_err();
    let wrapt_loops_api::LoopsError::InvalidDefinition(fields) = err else {
        panic!("{err:?}");
    };
    assert_eq!(fields[0].pointer, "/definition/triggers/0/kind");
    assert_eq!(fields[0].code, "admin_only");
    f.create_as(&f.admin_cx(), "Fictional admin", event_def("todo"))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_consumer_receives_every_event_and_only_the_envelope() {
    let late = LateEventTriggers::new();
    let spec = wrapt_loops::event_trigger_consumer(&late);
    assert_eq!(spec.name, "loops.events");
    assert!(matches!(spec.filter, EventFilter::All));
    assert!(spec.envelope_only);
}

#[tokio::test]
async fn a_matching_event_starts_one_run_with_the_event_as_context() {
    let f = Fx::new().await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    emit(&f, &events, "T-7", "todo").await;
    emit(&f, &events, "T-8", "done").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 0, "{report:?}");

    let made = runs(&f, &key).await;
    assert_eq!(made.len(), 1, "{made:?}");
    let (_, _, kind, trigger_key, context) = &made[0];
    assert_eq!(kind, TriggerKind::Event.as_str());
    let context = context.as_ref().unwrap();
    assert_eq!(context["event_type"], TYPE);
    assert_eq!(context["subject"], "T-7");
    assert_eq!(context["event_id"], trigger_key.as_str());
    // Ids and the type only: nothing of the payload.
    assert!(!context.to_string().contains("todo"));
}

#[tokio::test]
async fn an_event_about_an_entity_the_owner_cannot_read_makes_no_run() {
    let f = Fx::new().await;
    let events = registry(&f);
    let reader = listening(&f, event_def("todo")).await;
    let blind = listening(&f, event_def("todo")).await;
    for (key, owner) in [(&reader, 1u128), (&blind, 2)] {
        sqlx::query("UPDATE loops.loop SET owner_id = $1 WHERE number = $2")
            .bind(super::support::user(owner).as_uuid())
            .bind(super::support::runs::number(key))
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    let secret = entity(&f, "restricted", &[super::support::user(1).as_uuid()]).await;
    emit_about(&f, &events, "T-7", secret, "todo").await;
    // A filter that does not match must not be told apart either: still nothing.
    emit_about(&f, &events, "T-7", secret, "done").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 0, "{report:?}");
    assert_eq!(runs(&f, &reader).await.len(), 1);
    assert!(
        runs(&f, &blind).await.is_empty(),
        "no run, no trigger context, no payload"
    );
    // An event about a visible entity reaches both owners.
    let open = entity(&f, "org", &[]).await;
    emit_about(&f, &events, "T-8", open, "todo").await;
    drain(&f, &events).await;
    assert_eq!(runs(&f, &reader).await.len(), 2);
    assert_eq!(runs(&f, &blind).await.len(), 1);
}

#[tokio::test]
async fn an_event_delivered_twice_makes_one_run() {
    let f = Fx::new().await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    emit(&f, &events, "T-7", "todo").await;
    drain(&f, &events).await;
    // The consumer's dedupe record and then the run's trigger key each stop a second run.
    wrapt_testkit::events::replay(&events, f.test.db(), "loops.events")
        .await
        .unwrap();
    assert_eq!(runs(&f, &key).await.len(), 1);
    sqlx::query("DELETE FROM loops.processed_event WHERE consumer = 'loops.events'")
        .execute(f.test.admin())
        .await
        .unwrap();
    wrapt_testkit::events::replay(&events, f.test.db(), "loops.events")
        .await
        .unwrap();
    assert_eq!(runs(&f, &key).await.len(), 1);
}

#[tokio::test]
async fn a_consumer_that_was_stopped_replays_from_its_cursor() {
    let f = Fx::new().await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    // Three events arrive while no consumer runs (they are written, not handled).
    for n in 1..=3 {
        emit(&f, &events, &format!("T-{n}"), "todo").await;
    }
    assert!(runs(&f, &key).await.is_empty());
    drain(&f, &events).await;
    assert_eq!(runs(&f, &key).await.len(), 3);
}

#[tokio::test]
async fn a_trigger_published_after_the_worker_started_receives_later_events() {
    let f = Fx::new().await;
    let events = registry(&f);
    // The consumer has already run (and seen an event nobody listened to).
    emit(&f, &events, "T-1", "todo").await;
    drain(&f, &events).await;
    let key = listening(&f, event_def("todo")).await;
    assert!(
        runs(&f, &key).await.is_empty(),
        "the earlier event is not replayed to it"
    );
    emit(&f, &events, "T-2", "todo").await;
    drain(&f, &events).await;
    let made = runs(&f, &key).await;
    assert_eq!(made.len(), 1);
    assert_eq!(made[0].4.as_ref().unwrap()["subject"], "T-2");
}

/// The dedupe rows `loops.events` holds, by event id.
async fn handled(f: &Fx) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT event_id FROM loops.processed_event WHERE consumer = 'loops.events'")
        .fetch_all(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn an_event_consumed_with_no_trigger_leaves_a_dedupe_row_and_a_later_loop_does_not_replay_it()
{
    let f = Fx::new().await;
    let events = registry(&f);
    // Nobody listens yet: the event is consumed and recorded as handled (ADR-0056: a trigger
    // published later receives only later events).
    emit(&f, &events, "T-1", "todo").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 0, "{report:?}");
    assert_eq!(handled(&f).await.len(), 1);
    // A loop that lists the type is published afterwards; replaying the same event starts no run.
    let key = listening(&f, event_def("todo")).await;
    wrapt_testkit::events::replay(&events, f.test.db(), "loops.events")
        .await
        .unwrap();
    assert!(runs(&f, &key).await.is_empty());
    // A later event does start one.
    emit(&f, &events, "T-2", "todo").await;
    drain(&f, &events).await;
    assert_eq!(runs(&f, &key).await.len(), 1);
}

#[tokio::test]
async fn two_loops_that_match_one_event_each_get_a_run() {
    let f = Fx::new().await;
    let events = registry(&f);
    let a = listening(&f, event_def("todo")).await;
    let b = listening(&f, event_def("todo")).await;
    let other = listening(&f, event_def("done")).await;
    emit(&f, &events, "T-7", "todo").await;
    drain(&f, &events).await;
    assert_eq!(runs(&f, &a).await.len(), 1);
    assert_eq!(runs(&f, &b).await.len(), 1);
    assert!(runs(&f, &other).await.is_empty());
}

#[tokio::test]
async fn a_failed_fan_out_rolls_back_and_a_retry_starts_every_loop() {
    let f = Fx::new().await;
    let events = registry(&f);
    let a = listening(&f, event_def("todo")).await;
    let b = listening(&f, event_def("todo")).await;
    // A run of `b` cannot be inserted: the whole fan-out of the event fails, so `a` has no run
    // either and the event is not recorded as handled.
    let number = super::support::runs::number(&b);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "CREATE FUNCTION loops.fail_b() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
             IF NEW.loop_id = (SELECT id FROM loops.loop WHERE number = {number}) THEN
                 RAISE EXCEPTION 'injected';
             END IF;
             RETURN NEW;
         END $$"
    )))
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "CREATE TRIGGER fail_b BEFORE INSERT ON loops.run
         FOR EACH ROW EXECUTE FUNCTION loops.fail_b()",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    emit(&f, &events, "T-7", "todo").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 1, "{report:?}");
    assert!(runs(&f, &a).await.is_empty());
    assert!(runs(&f, &b).await.is_empty());
    let event_id: Uuid = f.events_of(TYPE).await[0].get("id");
    let handled: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM loops.processed_event
         WHERE consumer = 'loops.events' AND event_id = $1",
    )
    .bind(event_id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(handled, 0);

    sqlx::query("DROP TRIGGER fail_b ON loops.run")
        .execute(f.test.admin())
        .await
        .unwrap();
    wrapt_testkit::events::replay(&events, f.test.db(), "loops.events")
        .await
        .unwrap();
    assert_eq!(runs(&f, &a).await.len(), 1);
    assert_eq!(runs(&f, &b).await.len(), 1);
}

#[tokio::test]
async fn a_paused_or_unpublished_loop_gets_no_run() {
    let f = Fx::new().await;
    let events = registry(&f);
    let paused = listening(&f, event_def("todo")).await;
    f.service
        .pause(
            &f.admin_cx(),
            &paused,
            PauseLoop {
                reason: "Not now".into(),
                cancel_running: false,
            },
            None,
        )
        .await
        .unwrap();
    // A draft that was never published.
    let draft = f
        .create_as(&f.admin_cx(), "Fictional draft", event_def("todo"))
        .await
        .unwrap()
        .loop_
        .key;
    emit(&f, &events, "T-7", "todo").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 0, "{report:?}");
    assert!(runs(&f, &paused).await.is_empty());
    assert!(runs(&f, &draft).await.is_empty());
}

#[tokio::test]
async fn events_queue_by_default_and_a_full_queue_records_a_skip() {
    let f = Fx::new().await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    let detail = f.service.get(&f.cx(member(1)), &key).await.unwrap();
    assert_eq!(
        detail.current.unwrap().definition.concurrency,
        Some(ConcurrencyDecl {
            mode: ConcurrencyMode::Queue,
            parallel: None
        })
    );
    // One run active (its workflow is not drained) plus 50 waiting, then one skipped.
    for n in 1..=52 {
        emit(&f, &events, &format!("T-{n}"), "todo").await;
    }
    drain(&f, &events).await;
    let made = runs(&f, &key).await;
    assert_eq!(made.len(), 52);
    let skipped: Vec<_> = made.iter().filter(|r| r.0 == "skipped").collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].1.as_deref(), Some("queue_full"));
    // The first run holds the slot (its workflow is queued to start); 50 wait.
    assert_eq!(made.iter().filter(|r| r.0 == "queued").count(), 51);
}

#[tokio::test]
async fn the_agent_prompt_names_the_event_type_and_subject_only() {
    use wrapt_ai_api::AgentStop;
    use wrapt_loops_api::LoopClass;

    let f = Fx::new().await;
    let events = registry(&f);
    let def = LoopDefinition {
        class: Some(LoopClass::Agent),
        instructions: "Look at the subject and report.".to_owned(),
        triggers: vec![on_event(&[TYPE], &[("status", json!("todo"))])],
        ..LoopDefinition::default()
    };
    let key = listening(&f, def).await;
    f.ai.push(
        vec![],
        Ok(super::support::agent::outcome(AgentStop::Completed, "ok")),
    );
    emit(&f, &events, "T-7", "todo").await;
    drain(&f, &events).await;
    f.drain().await;
    let calls = f.ai.inner.calls();
    assert_eq!(calls.len(), 1);
    let wrapt_ai_api::testing::RecordedInput::Agent { input, .. } = &calls[0].input else {
        panic!("an agent call");
    };
    let line = input.variables["trigger_context"].as_str().unwrap();
    assert!(line.contains(TYPE) && line.contains("T-7"), "{line}");
    assert!(!line.contains("todo"), "{line}");
    assert_eq!(input.variables["trigger_kind"], "event");
    let _ = key;
}

/// Moves the loop `key` and the entity `subject` into `project`.
async fn place(f: &Fx, project: Uuid, key: Option<&str>, subject: Option<Uuid>) {
    if let Some(key) = key {
        sqlx::query("UPDATE loops.loop SET project_id = $1 WHERE number = $2")
            .bind(project)
            .bind(super::support::runs::number(key))
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    if let Some(id) = subject {
        sqlx::query("UPDATE graph.entity SET project_id = $1 WHERE id = $2")
            .bind(project)
            .bind(id)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_event_about_another_projects_entity_does_not_fire_the_loop() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    place(&f, alpha, Some(&key), None).await;
    // The owner reaches both projects, yet an event of the first project is not the loop's.
    let elsewhere = entity(&f, "org", &[]).await;
    let here = entity(&f, "org", &[]).await;
    place(&f, alpha, None, Some(here)).await;
    emit_about(&f, &events, "T-7", elsewhere, "todo").await;
    drain(&f, &events).await;
    assert!(runs(&f, &key).await.is_empty(), "another project's event");
    emit_about(&f, &events, "T-8", here, "todo").await;
    drain(&f, &events).await;
    assert_eq!(runs(&f, &key).await.len(), 1);
}

#[tokio::test]
async fn an_archived_project_records_an_event_as_skipped_and_starts_nothing() {
    let f = Fx::new().await;
    let alpha = f.pproject("Alpha").await;
    let events = registry(&f);
    let key = listening(&f, event_def("todo")).await;
    let subject = entity(&f, "org", &[]).await;
    place(&f, alpha, Some(&key), Some(subject)).await;
    f.projects.archive(alpha);
    emit_about(&f, &events, "T-7", subject, "todo").await;
    let report = drain(&f, &events).await;
    assert_eq!(report.parked["loops.events"], 0, "{report:?}");
    let made = runs(&f, &key).await;
    assert_eq!(made.len(), 1, "{made:?}");
    assert_eq!(made[0].0, "skipped");
    assert_eq!(made[0].1.as_deref(), Some("project_archived"));
}

/// The move's pause-all path writes `loops.loop.paused` and `loops.loop.resumed` at version 2,
/// whose cause may be `moving` (OV4f, ADR-0006: version 1 stays frozen).
#[tokio::test]
async fn the_moves_pause_and_resume_emit_version_two_with_the_moving_cause() {
    let f = Fx::new().await;
    let key = listening(&f, digest_def()).await;
    let cx = f.admin_cx();
    f.service.freeze_for_move(&cx).await.unwrap();
    let paused = f.events_of("loops.loop.paused").await;
    assert_eq!(paused.len(), 1);
    assert_eq!(paused[0].get::<i16, _>("schema_version"), 2);
    assert_eq!(paused[0].get::<Value, _>("payload")["cause"], "moving");
    f.service.unfreeze_after_move(&cx).await.unwrap();
    let resumed = f.events_of("loops.loop.resumed").await;
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].get::<i16, _>("schema_version"), 2);
    assert_eq!(
        resumed[0].get::<Value, _>("payload")["previous_cause"],
        "moving"
    );
    drop(key);
}

/// A stored version-1 payload is read as version 2 by a consumer: the upcast changes nothing.
#[tokio::test]
async fn a_stored_version_one_pause_is_read_as_version_two() {
    let f = Fx::new().await;
    let events = registry(&f);
    let paused = events
        .upcast(
            "loops.loop.paused",
            1,
            json!({"cause":"frozen","reason":"Fictional incident","cancel_running":false}),
        )
        .unwrap();
    assert_eq!(paused.version, 2);
    assert!(paused.known);
    let read: wrapt_loops_api::LoopPausedV2 = serde_json::from_value(paused.payload).unwrap();
    assert_eq!(read.cause, wrapt_loops_api::PauseCause::Frozen);
    let resumed = events
        .upcast("loops.loop.resumed", 1, json!({"previous_cause":"manual"}))
        .unwrap();
    assert_eq!(resumed.version, 2);
    let read: wrapt_loops_api::LoopResumedV2 = serde_json::from_value(resumed.payload).unwrap();
    assert_eq!(
        read.previous_cause,
        Some(wrapt_loops_api::PauseCause::Manual)
    );
}
