//! Pause, resume, archive, freeze, and the schedule sync job each write enqueues (plan G2).

use serde_json::Value;
use sqlx::Row;
use wrapt_core::actor::AgentKind;
use wrapt_loops_api::{FreezeLoops, LoopStatus, LoopsError, PauseCause, PauseLoop};
use wrapt_testkit::jobs::jobs_of_kind;

use super::support::{Fx, admin, member, sandbox_def, user};

fn pause(reason: &str) -> PauseLoop {
    PauseLoop {
        reason: reason.into(),
        cancel_running: false,
    }
}

async fn active(f: &Fx, name: &str) -> String {
    let made = f.create(name, sandbox_def("Work.")).await;
    f.publish(&made.loop_.key).await;
    made.loop_.key
}

async fn chip(f: &Fx, key: &str) -> (Option<String>, String) {
    let number: i64 = key.trim_start_matches("L-").parse().unwrap();
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = $1")
        .bind(number)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let row = sqlx::query("SELECT chip_state, state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    (row.get("chip_state"), row.get("state"))
}

#[tokio::test]
async fn pause_needs_a_reason_and_records_cause_and_flag() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let me = f.cx(member(1));
    let err = f
        .service
        .pause(&me, &key, pause("  "), None)
        .await
        .unwrap_err();
    assert_eq!(err.field_errors()[0].pointer, "/reason");
    let paused = f
        .service
        .pause(
            &me,
            &key,
            PauseLoop {
                reason: "Vendor outage".into(),
                cancel_running: true,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(paused.status, LoopStatus::Paused);
    let info = paused.paused.unwrap();
    assert_eq!(info.cause, PauseCause::Manual);
    assert_eq!(info.reason.as_deref(), Some("Vendor outage"));
    assert!(info.cancel_running && info.paused_at.is_some());
    assert_eq!(chip(&f, &key).await.0.as_deref(), Some("paused"));
    let events = f.events_of("loops.loop.paused").await;
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["cause"], "manual");
    assert_eq!(payload["cancel_running"], true);
    // Pausing twice, or a draft, is a state conflict.
    assert!(matches!(
        f.service
            .pause(&me, &key, pause("again"), None)
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
    let draft = f.create("Draft", sandbox_def("x")).await.loop_.key;
    assert!(matches!(
        f.service
            .pause(&me, &draft, pause("no"), None)
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
}

#[tokio::test]
async fn resume_returns_to_active_and_clears_the_pause() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let me = f.cx(member(1));
    assert!(matches!(
        f.service.resume(&me, &key, None).await.unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
    f.service
        .pause(&me, &key, pause("Hold"), None)
        .await
        .unwrap();
    sqlx::query("UPDATE loops.loop SET consecutive_failures = 2")
        .execute(f.test.admin())
        .await
        .unwrap();
    let resumed = f.service.resume(&me, &key, None).await.unwrap();
    assert_eq!(resumed.status, LoopStatus::Active);
    assert!(resumed.paused.is_none());
    assert_eq!(resumed.consecutive_failures, 0);
    assert_eq!(chip(&f, &key).await.0.as_deref(), Some("active"));
    let payload: Value = f.events_of("loops.loop.resumed").await[0].get("payload");
    assert_eq!(payload["previous_cause"], "manual");
}

#[tokio::test]
async fn archive_retires_the_loop_in_the_graph_too() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let me = f.cx(member(1));
    let archived = f.service.archive(&me, &key, None).await.unwrap();
    assert_eq!(archived.status, LoopStatus::Archived);
    assert!(archived.archived_at.is_some());
    let (chip_state, state) = chip(&f, &key).await;
    assert_eq!(
        (chip_state.as_deref(), state.as_str()),
        (Some("archived"), "archived")
    );
    assert_eq!(f.events_of("loops.loop.archived").await.len(), 1);
    assert!(matches!(
        f.service.archive(&me, &key, None).await.unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
    // An archived loop is read-only for drafts and publishing.
    assert!(matches!(
        f.service
            .save_draft(
                &me,
                &key,
                wrapt_loops_api::SaveDraft {
                    definition: sandbox_def("y"),
                    keep_unavailable_plugin_tools: false,
                },
                None
            )
            .await
            .unwrap_err(),
        LoopsError::LoopNotActive(_)
    ));
}

#[tokio::test]
async fn agents_cannot_publish_pause_resume_archive_or_freeze() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let agent = f.agent_cx(1, AgentKind::Thread);
    let v = f
        .service
        .get(&f.cx(member(1)), &key)
        .await
        .unwrap()
        .loop_
        .version;
    assert_eq!(
        f.service
            .pause(&agent, &key, pause("no"), Some(v))
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    assert_eq!(
        f.service.resume(&agent, &key, Some(v)).await.unwrap_err(),
        LoopsError::Forbidden
    );
    assert_eq!(
        f.service.archive(&agent, &key, Some(v)).await.unwrap_err(),
        LoopsError::Forbidden
    );
    assert_eq!(
        f.service
            .freeze_all(&agent, FreezeLoops::default())
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    assert_eq!(
        f.service.unfreeze_all(&agent).await.unwrap_err(),
        LoopsError::Forbidden
    );
    // The loop is untouched.
    assert_eq!(
        f.service
            .get(&f.cx(member(1)), &key)
            .await
            .unwrap()
            .loop_
            .status,
        LoopStatus::Active
    );
}

#[tokio::test]
async fn non_owners_cannot_change_the_lifecycle() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let other = f.cx(member(2));
    assert_eq!(
        f.service
            .pause(&other, &key, pause("x"), None)
            .await
            .unwrap_err(),
        LoopsError::NotOwner
    );
    assert_eq!(
        f.service.archive(&other, &key, None).await.unwrap_err(),
        LoopsError::NotOwner
    );
    // An admin may.
    assert!(
        f.service
            .pause(&f.admin_cx(), &key, pause("Admin hold"), None)
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn freeze_pauses_every_active_loop_and_unfreeze_resumes_only_those() {
    let f = Fx::new().await;
    let a = active(&f, "A").await;
    let b = active(&f, "B").await;
    let manual = active(&f, "Manual hold").await;
    let draft = f.create("Draft", sandbox_def("x")).await.loop_.key;
    f.service
        .pause(&f.cx(member(1)), &manual, pause("By hand"), None)
        .await
        .unwrap();

    // Needs an admin, and a recent authentication.
    assert_eq!(
        f.service
            .freeze_all(&f.cx(member(1)), FreezeLoops::default())
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    let stale = f.cx(admin(9));
    assert_eq!(
        f.service
            .freeze_all(&stale, FreezeLoops::default())
            .await
            .unwrap_err(),
        LoopsError::StepUpRequired
    );
    let cx = f.admin_cx();
    let frozen = f
        .service
        .freeze_all(
            &cx,
            FreezeLoops {
                reason: Some("Incident 7".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(frozen.changed, 2);
    for key in [&a, &b] {
        let l = f.service.get(&cx, key).await.unwrap().loop_;
        let p = l.paused.unwrap();
        assert_eq!(
            (l.status, p.cause),
            (LoopStatus::Paused, PauseCause::Frozen)
        );
        assert_eq!(p.reason.as_deref(), Some("Incident 7"));
    }
    assert_eq!(
        f.service.get(&cx, &draft).await.unwrap().loop_.status,
        LoopStatus::Draft
    );
    assert_eq!(
        f.service
            .get(&cx, &manual)
            .await
            .unwrap()
            .loop_
            .paused
            .unwrap()
            .cause,
        PauseCause::Manual
    );
    // The owner cannot lift a freeze.
    assert_eq!(
        f.service
            .resume(&f.cx(member(1)), &a, None)
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    // Unfreeze: only the frozen ones.
    assert_eq!(
        f.service.unfreeze_all(&f.cx(member(1))).await.unwrap_err(),
        LoopsError::Forbidden
    );
    let resumed = f.service.unfreeze_all(&cx).await.unwrap();
    assert_eq!(resumed.changed, 2);
    for key in [&a, &b] {
        assert_eq!(
            f.service.get(&cx, key).await.unwrap().loop_.status,
            LoopStatus::Active
        );
    }
    assert_eq!(
        f.service.get(&cx, &manual).await.unwrap().loop_.status,
        LoopStatus::Paused
    );
    // A second unfreeze finds nothing.
    assert_eq!(f.service.unfreeze_all(&cx).await.unwrap().changed, 0);
}

#[tokio::test]
async fn every_trigger_or_status_write_bumps_the_generation_and_enqueues_a_keyed_sync() {
    let f = Fx::new().await;
    let made = f.create("Fictional", sandbox_def("Work.")).await;
    let key = made.loop_.key.clone();
    let id = made.loop_.id.as_uuid();
    let jobs = || async {
        jobs_of_kind(&f.jobs, f.test.db(), "loops.sync_schedules")
            .await
            .unwrap()
    };
    // Create and save_draft change no schedule: no sync, generation 0.
    assert!(jobs().await.is_empty());
    assert_eq!(f.loop_col(&key, "schedule_generation").await, 0);

    let me = f.cx(member(1));
    f.publish(&key).await;
    f.service
        .pause(&me, &key, pause("Hold"), None)
        .await
        .unwrap();
    f.service.resume(&me, &key, None).await.unwrap();
    f.service.archive(&me, &key, None).await.unwrap();
    assert_eq!(f.loop_col(&key, "schedule_generation").await, 4);
    // One job per generation, with the documented keys, none of them run yet.
    let mut rows = jobs().await;
    rows.sort_by_key(|r| r.args["generation"].as_i64());
    assert_eq!(
        rows.len(),
        4,
        "a second write while a sync is pending gets its own job"
    );
    for (i, r) in rows.iter().enumerate() {
        let generation = i64::try_from(i).unwrap() + 1;
        assert_eq!(r.args["generation"], generation);
        assert_eq!(r.args["loop_id"], id.to_string());
        assert_eq!(
            r.unique_key.as_deref(),
            Some(format!("loops.sync_schedules:{id}:{generation}").as_str())
        );
        assert_eq!(
            r.ordering_key.as_deref(),
            Some(format!("loops.sync:{id}").as_str())
        );
    }
}

#[tokio::test]
async fn a_refused_write_enqueues_nothing_and_changes_no_generation() {
    let f = Fx::new().await;
    let made = f.create("Fictional", sandbox_def("Work.")).await;
    let key = made.loop_.key;
    let me = f.cx(member(1));
    // Wrong digest: the transaction rolls back before anything is enqueued.
    let _ = f
        .service
        .publish(
            &me,
            &key,
            wrapt_loops_api::PublishLoop {
                access_digest: "x".into(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(
        jobs_of_kind(&f.jobs, f.test.db(), "loops.sync_schedules")
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(f.loop_col(&key, "schedule_generation").await, 0);
    // A pause refused for a draft leaves no job either.
    let _ = f
        .service
        .pause(&me, &key, pause("no"), None)
        .await
        .unwrap_err();
    assert!(
        jobs_of_kind(&f.jobs, f.test.db(), "loops.sync_schedules")
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_enqueue_commits_with_the_write_not_before() {
    // The sync job row and the loop row appear in the same transaction: the job's correlation id
    // is the event's, and both exist exactly once after a single publish.
    let f = Fx::new().await;
    let key = f.create("Fictional", sandbox_def("Work.")).await.loop_.key;
    f.publish(&key).await;
    let event_correlation: uuid::Uuid = sqlx::query_scalar(
        "SELECT correlation_id FROM events.outbox WHERE type = 'loops.loop.version_published'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let rows = jobs_of_kind(&f.jobs, f.test.db(), "loops.sync_schedules")
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].correlation_id.as_uuid(), event_correlation);
}

#[tokio::test]
async fn events_carry_the_documented_payloads_and_validate_against_their_schemas() {
    let f = Fx::new().await;
    let key = active(&f, "Fictional").await;
    let me = f.cx(member(1));
    f.service
        .pause(&me, &key, pause("Hold"), None)
        .await
        .unwrap();
    f.service.resume(&me, &key, None).await.unwrap();
    f.service
        .update(
            &me,
            &key,
            wrapt_loops_api::UpdateLoop {
                name: Some("Renamed".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    f.service.archive(&me, &key, None).await.unwrap();
    let catalog = f.events.catalog();
    let mut seen = 0;
    for info in catalog.iter().filter(|i| i.module == "loops") {
        let schema = info.versions[0].schema.clone().to_value();
        let validator = jsonschema::validator_for(&schema).unwrap();
        for row in f.events_of(&info.event_type).await {
            let payload: Value = row.get("payload");
            assert!(
                validator.is_valid(&payload),
                "{}: {payload}",
                info.event_type
            );
            seen += 1;
        }
    }
    // created, updated x2 (draft saved is not here; rename and ...), published, paused, resumed, archived
    assert!(seen >= 6, "{seen}");
    let created: Value = f.events_of("loops.loop.created").await[0].get("payload");
    assert_eq!(created["class"], "sandbox");
    assert_eq!(created["owner_id"], user(1).as_uuid().to_string());
    let updated: Value = f.events_of("loops.loop.updated").await[0].get("payload");
    assert_eq!(updated["changes"]["name"]["to"], "Renamed");
    // The subject is the loop; facets route by status.
    let facets: Value = f.events_of("loops.loop.archived").await[0].get("facets");
    assert_eq!(facets["status"], "archived");
    let subject: String = f.events_of("loops.loop.archived").await[0].get("subject_ref");
    assert_eq!(subject, key);
}
