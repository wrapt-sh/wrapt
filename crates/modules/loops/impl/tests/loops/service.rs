//! Create, read, update, drafts, access and publish (plan G2 item 2).

use serde_json::Value;
use sqlx::Row;
use wrapt_core::Version;
use wrapt_core::actor::AgentKind;
use wrapt_loops_api::{
    CreateLoop, ListLoops, LoopClass, LoopDefinition, LoopStatus, LoopsError, PublishLoop,
    SaveDraft, TaskMode, UpdateLoop, VersionState,
};

use super::support::{Fx, cron, digest_def, guest, member, sandbox_def, user};

fn pointers(e: &LoopsError) -> Vec<String> {
    e.field_errors().iter().map(|f| f.pointer.clone()).collect()
}

#[tokio::test]
async fn create_from_a_template_makes_a_draft_with_version_one_and_its_triggers() {
    let f = Fx::new().await;
    let made = f.create("Fictional digest", digest_def()).await;
    let l = &made.loop_;
    assert_eq!(l.key, "L-1");
    assert_eq!(l.status, LoopStatus::Draft);
    assert_eq!(l.owner_id, user(1));
    assert_eq!((l.current_version, l.draft_version), (None, Some(1)));
    assert_eq!(l.class, Some(LoopClass::Workflow));
    assert!(made.current.is_none() && made.next_fires.is_empty());
    let draft = made.draft.unwrap();
    assert_eq!(draft.version, 1);
    assert_eq!(draft.state, VersionState::Draft);
    let d = &draft.definition;
    assert_eq!(d.template.as_deref(), Some("test_fixture@1"));
    assert_eq!(d.triggers.len(), 1);
    assert_eq!(d.triggers[0].cron.as_deref(), Some("0 8 * * 1"));
    assert_eq!(d.triggers[0].timezone.as_deref(), Some("UTC"));
    assert_eq!(d.limits.wall_clock_minutes, Some(10));
    assert!(d.reads.integrations.is_empty());
    assert_eq!(d.writes, ["notes.create"]);
    assert_eq!(d.inputs["period_days"], 7);
    assert_eq!(draft.policies["notes:write"]["mode"], "direct");
    assert_eq!(draft.policies["*"]["mode"], "deny");
    assert!(draft.allowed_tools.contains(&"toolset:tasks".to_owned()));
    assert!(
        draft
            .allowed_tools
            .contains(&"tool:notes.create".to_owned())
    );
    assert!(
        draft
            .allowed_tools
            .contains(&"tool:loops.report_run".to_owned())
    );
    // The triggers are rows of the version.
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM loops.trigger")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1);
    // The graph entity exists with the status as its chip.
    let chip: Option<String> =
        sqlx::query_scalar("SELECT chip_state FROM graph.entity WHERE id = $1")
            .bind(l.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(chip.as_deref(), Some("draft"));
}

#[tokio::test]
async fn create_a_custom_loop_defaults_to_the_sandbox_class() {
    let f = Fx::new().await;
    let made = f
        .create("Fictional custom", sandbox_def("Look around."))
        .await;
    let d = made.draft.unwrap().definition;
    assert_eq!(d.class, Some(LoopClass::Sandbox));
    assert_eq!(d.limits.wall_clock_minutes, Some(60));
    assert_eq!(d.task_mode, Some(TaskMode::Suggest));
    assert!(made.loop_.paused.is_none());
}

#[tokio::test]
async fn a_workflow_without_a_template_is_refused_with_a_pointer() {
    let f = Fx::new().await;
    let err = f
        .service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: None,
                name: "Fictional".into(),
                task_ref: None,
                definition: LoopDefinition {
                    class: Some(LoopClass::Workflow),
                    ..sandbox_def("x")
                },
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), "invalid_definition");
    assert_eq!(pointers(&err), ["/definition/template"]);
}

#[tokio::test]
async fn definition_rules_are_enforced_on_create() {
    let f = Fx::new().await;
    let try_create = |definition: LoopDefinition| {
        let f = &f;
        async move {
            f.service
                .create(
                    &f.cx(member(1)),
                    CreateLoop {
                        project: None,
                        name: "Fictional".into(),
                        task_ref: None,
                        definition,
                        keep_unavailable_plugin_tools: false,
                    },
                )
                .await
                .unwrap_err()
        }
    };
    let long = try_create(sandbox_def(&"x".repeat(20_001))).await;
    assert_eq!(pointers(&long), ["/definition/instructions"]);
    let cron_err = try_create(LoopDefinition {
        triggers: vec![cron("*/5 * * *")],
        ..sandbox_def("x")
    })
    .await;
    assert_eq!(pointers(&cron_err), ["/definition/triggers/0/cron"]);
    let mut zone = cron("0 8 * * *");
    zone.timezone = Some("Mars/Olympus".into());
    let zone_err = try_create(LoopDefinition {
        triggers: vec![zone],
        ..sandbox_def("x")
    })
    .await;
    assert_eq!(pointers(&zone_err), ["/definition/triggers/0/timezone"]);
    let bad_tool = try_create(LoopDefinition {
        writes: vec!["tasks".into()],
        ..sandbox_def("x")
    })
    .await;
    assert_eq!(pointers(&bad_tool), ["/definition/writes/0"]);
    let parallel = try_create(LoopDefinition {
        concurrency: Some(wrapt_loops_api::ConcurrencyDecl {
            mode: wrapt_loops_api::ConcurrencyMode::Parallel,
            parallel: Some(6),
        }),
        ..sandbox_def("x")
    })
    .await;
    assert_eq!(pointers(&parallel), ["/definition/concurrency/parallel"]);
    let blank = f
        .service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: None,
                name: "  ".into(),
                task_ref: None,
                definition: sandbox_def("x"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&blank), ["/name"]);
    let task = f
        .service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: None,
                name: "Fictional".into(),
                task_ref: Some("N-4".into()),
                definition: sandbox_def("x"),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&task), ["/task_ref"]);
}

#[tokio::test]
async fn task_mode_create_is_an_admin_decision() {
    let f = Fx::new().await;
    let def = LoopDefinition {
        task_mode: Some(TaskMode::Create),
        ..sandbox_def("x")
    };
    let err = f
        .service
        .create(
            &f.cx(member(1)),
            CreateLoop {
                project: None,
                name: "Fictional".into(),
                task_ref: None,
                definition: def.clone(),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&err), ["/definition/task_mode"]);
    let made = f
        .service
        .create(
            &f.admin_cx(),
            CreateLoop {
                project: None,
                name: "Fictional".into(),
                task_ref: None,
                definition: def.clone(),
                keep_unavailable_plugin_tools: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        made.draft.unwrap().definition.task_mode,
        Some(TaskMode::Create)
    );
    // The owner (a member) may keep editing a loop an admin set to create, but cannot set it
    // on another loop.
    let key = made.loop_.key;
    f.service
        .update(
            &f.admin_cx(),
            &key,
            UpdateLoop {
                owner_id: Some(user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    f.service
        .save_draft(
            &f.cx(member(2)),
            &key,
            SaveDraft {
                definition: def.clone(),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let other = f.create("Another", sandbox_def("x")).await;
    let err = f
        .service
        .save_draft(
            &f.cx(member(1)),
            &other.loop_.key,
            SaveDraft {
                definition: def,
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&err), ["/definition/task_mode"]);
}

#[tokio::test]
async fn guests_and_run_agents_cannot_create_but_thread_agents_can() {
    let f = Fx::new().await;
    let input = || CreateLoop {
        project: None,
        name: "Fictional".into(),
        task_ref: None,
        definition: sandbox_def("x"),
        keep_unavailable_plugin_tools: false,
    };
    assert_eq!(
        f.service
            .create(&f.cx(guest(3)), input())
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    assert_eq!(
        f.service
            .create(&f.agent_cx(1, AgentKind::LoopRun), input())
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    let made = f
        .service
        .create(&f.agent_cx(2, AgentKind::Thread), input())
        .await
        .unwrap();
    assert_eq!(made.loop_.status, LoopStatus::Draft);
    assert_eq!(made.loop_.owner_id, user(2));
}

#[tokio::test]
async fn get_and_list_page_newest_first() {
    let f = Fx::new().await;
    for n in 1..=3 {
        f.create(&format!("Fictional {n}"), sandbox_def("x")).await;
    }
    let me = f.cx(member(2));
    let first = f
        .service
        .list(
            &me,
            ListLoops {
                project: None,
                limit: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        first
            .items
            .iter()
            .map(|l| l.key.as_str())
            .collect::<Vec<_>>(),
        ["L-3", "L-2"]
    );
    let second = f
        .service
        .list(
            &me,
            ListLoops {
                project: None,
                limit: Some(2),
                cursor: first.next_cursor,
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(second.items.len(), 1);
    assert!(second.next_cursor.is_none());
    f.publish("L-2").await;
    let active = f
        .service
        .list(
            &me,
            ListLoops {
                project: None,
                status: Some(LoopStatus::Active),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(active.items.len(), 1);
    assert_eq!(active.items[0].key, "L-2");
    assert!(f.service.get(&me, "L-9").await.is_err());
    assert_eq!(
        f.service.get(&me, "nope").await.unwrap_err(),
        LoopsError::NotFound
    );
    assert_eq!(
        f.service
            .list(
                &me,
                ListLoops {
                    project: None,
                    limit: Some(0),
                    ..Default::default()
                }
            )
            .await
            .unwrap_err()
            .code(),
        "validation_failed"
    );
}

#[tokio::test]
async fn save_draft_replaces_the_draft_and_never_touches_a_published_version() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("First words.")).await;
    // Replace the only draft: still version 1.
    let v = f
        .service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: sandbox_def("Better words."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.version, 1);
    assert_eq!(v.definition.instructions, "Better words.");
    f.publish("L-1").await;
    // A draft after publishing is version 2; version 1 stays as published.
    let v2 = f
        .service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: sandbox_def("Newer words."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(v2.version, 2);
    assert_eq!(v2.state, VersionState::Draft);
    let v1 = f
        .service
        .get_version(&f.cx(member(1)), "L-1", 1)
        .await
        .unwrap();
    assert_eq!(v1.state, VersionState::Published);
    assert_eq!(v1.definition.instructions, "Better words.");
    // Replacing the draft again keeps number 2 and still leaves v1 alone.
    let v2b = f
        .service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: sandbox_def("Newest words."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(v2b.version, 2);
    let versions = f
        .service
        .list_versions(&f.cx(member(1)), "L-1")
        .await
        .unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| (v.version, v.state))
            .collect::<Vec<_>>(),
        [(2, VersionState::Draft), (1, VersionState::Published)]
    );
    let detail = f.service.get(&f.cx(member(1)), "L-1").await.unwrap();
    assert_eq!(
        detail.current.unwrap().definition.instructions,
        "Better words."
    );
    assert_eq!(
        detail.draft.unwrap().definition.instructions,
        "Newest words."
    );
}

#[tokio::test]
async fn allowed_tools_are_derived_at_save_time_and_frozen_with_the_version() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    let with_tasks = LoopDefinition {
        writes: vec!["tasks.create".into()],
        ..sandbox_def("x")
    };
    let v = f
        .service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: with_tasks,
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        v.allowed_tools,
        [
            "tool:loops.report_run",
            "tool:tasks.create",
            "toolset:ab",
            "toolset:campaigns",
            "toolset:core",
            "toolset:crm",
            "toolset:meetings",
            "toolset:notes",
            "toolset:product",
            "toolset:revenue",
            "toolset:tasks",
            "toolset:threads",
            "toolset:web"
        ]
    );
    f.publish("L-1").await;
    let with_notes = LoopDefinition {
        writes: vec!["notes.create".into()],
        ..sandbox_def("x")
    };
    f.service
        .save_draft(
            &f.cx(member(1)),
            "L-1",
            SaveDraft {
                definition: with_notes,
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let v1 = f
        .service
        .get_version(&f.cx(member(1)), "L-1", 1)
        .await
        .unwrap();
    assert_eq!(
        v1.allowed_tools,
        [
            "tool:loops.report_run",
            "tool:tasks.create",
            "toolset:ab",
            "toolset:campaigns",
            "toolset:core",
            "toolset:crm",
            "toolset:meetings",
            "toolset:notes",
            "toolset:product",
            "toolset:revenue",
            "toolset:tasks",
            "toolset:threads",
            "toolset:web"
        ]
    );
    let v2 = f
        .service
        .get_version(&f.cx(member(1)), "L-1", 2)
        .await
        .unwrap();
    assert!(v2.allowed_tools.contains(&"tool:notes.create".to_owned()));
    assert!(!v2.allowed_tools.contains(&"tool:tasks.create".to_owned()));
}

#[tokio::test]
async fn thread_agents_save_drafts_with_an_expected_version_and_run_agents_cannot() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    let cx = f.agent_cx(1, AgentKind::Thread);
    let save = |expected: Option<Version>| {
        let cx = &cx;
        let f = &f;
        async move {
            f.service
                .save_draft(
                    cx,
                    "L-1",
                    SaveDraft {
                        definition: sandbox_def("Agent words."),
                        keep_unavailable_plugin_tools: false,
                    },
                    expected,
                )
                .await
        }
    };
    assert_eq!(
        save(None).await.unwrap_err(),
        LoopsError::PreconditionRequired
    );
    let current = f
        .service
        .get(&f.cx(member(1)), "L-1")
        .await
        .unwrap()
        .loop_
        .version;
    let stale = Version::try_from(current.get() + 5).unwrap();
    assert_eq!(
        save(Some(stale)).await.unwrap_err(),
        LoopsError::VersionConflict { current }
    );
    assert_eq!(
        save(Some(current)).await.unwrap().definition.instructions,
        "Agent words."
    );
    assert_eq!(
        f.service
            .save_draft(
                &f.agent_cx(1, AgentKind::LoopRun),
                "L-1",
                SaveDraft {
                    definition: sandbox_def("x"),
                    keep_unavailable_plugin_tools: false,
                },
                None,
            )
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
}

#[tokio::test]
async fn only_the_owner_or_an_admin_edits() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    let save = |cx| {
        let f = &f;
        async move {
            f.service
                .save_draft(
                    &cx,
                    "L-1",
                    SaveDraft {
                        definition: sandbox_def("y"),
                        keep_unavailable_plugin_tools: false,
                    },
                    None,
                )
                .await
        }
    };
    assert_eq!(
        save(f.cx(member(2))).await.unwrap_err(),
        LoopsError::NotOwner
    );
    assert!(save(f.admin_cx()).await.is_ok());
    assert!(save(f.cx(member(1))).await.is_ok());
}

#[tokio::test]
async fn update_changes_name_task_and_owner_by_the_rules() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    let me = f.cx(member(1));
    let l = f
        .service
        .update(
            &me,
            "L-1",
            UpdateLoop {
                name: Some("Renamed".into()),
                task_ref: Some(Some("T-12".into())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        (l.name.as_str(), l.task_ref.as_deref()),
        ("Renamed", Some("T-12"))
    );
    // The graph title follows.
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(l.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Renamed");
    // Clearing the task link.
    let l = f
        .service
        .update(
            &me,
            "L-1",
            UpdateLoop {
                task_ref: Some(None),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert!(l.task_ref.is_none());
    // A change that changes nothing keeps the version.
    let same = f
        .service
        .update(
            &me,
            "L-1",
            UpdateLoop {
                name: Some("Renamed".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(same.version, l.version);
    // Owner change: admin only, to an active member.
    assert_eq!(
        f.service
            .update(
                &me,
                "L-1",
                UpdateLoop {
                    owner_id: Some(user(2)),
                    ..Default::default()
                },
                None
            )
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    let err = f
        .service
        .update(
            &f.admin_cx(),
            "L-1",
            UpdateLoop {
                owner_id: Some(user(3)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&err), ["/owner_id"], "a guest cannot own loops");
    let moved = f
        .service
        .update(
            &f.admin_cx(),
            "L-1",
            UpdateLoop {
                owner_id: Some(user(2)),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(moved.owner_id, user(2));
    // The old owner can no longer change it.
    assert_eq!(
        f.service
            .update(
                &me,
                "L-1",
                UpdateLoop {
                    name: Some("Mine".into()),
                    ..Default::default()
                },
                None
            )
            .await
            .unwrap_err(),
        LoopsError::NotOwner
    );
    // Agents never update.
    assert_eq!(
        f.service
            .update(
                &f.agent_cx(2, AgentKind::Thread),
                "L-1",
                UpdateLoop {
                    name: Some("Agent".into()),
                    ..Default::default()
                },
                Some(moved.version),
            )
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    // A stale version.
    assert!(matches!(
        f.service
            .update(
                &f.cx(member(2)),
                "L-1",
                UpdateLoop {
                    name: Some("Late".into()),
                    ..Default::default()
                },
                Some(Version::INITIAL),
            )
            .await
            .unwrap_err(),
        LoopsError::VersionConflict { .. }
    ));
}

#[tokio::test]
async fn effective_access_lists_what_the_confirmation_shows() {
    let f = Fx::new().await;
    f.create(
        "Fictional",
        LoopDefinition {
            writes: vec!["tasks.create".into()],
            ..sandbox_def("x")
        },
    )
    .await;
    let me = f.cx(member(1));
    let a = f.service.effective_access(&me, "L-1").await.unwrap();
    assert_eq!(a.version, 1);
    assert!(a.reads.integrations.is_empty());
    // A member holding no restricted class would hold none in a run.
    assert!(a.classes.is_empty());
    assert_eq!(a.writes, ["tasks.create"]);
    assert_eq!(a.task_mode, TaskMode::Suggest);
    assert!(a.outbound.is_empty());
    assert_eq!(a.policies["tasks:write"]["mode"], "review");
    assert_eq!(a.digest.len(), 64);
    // The same access, the same digest; instructions are not access.
    f.service
        .save_draft(
            &me,
            "L-1",
            SaveDraft {
                definition: LoopDefinition {
                    writes: vec!["tasks.create".into()],
                    ..sandbox_def("other words")
                },
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        f.service.effective_access(&me, "L-1").await.unwrap().digest,
        a.digest
    );
    // Wider access, another digest.
    f.service
        .save_draft(
            &me,
            "L-1",
            SaveDraft {
                definition: LoopDefinition {
                    reads: wrapt_loops_api::ReadsDecl {
                        integrations: vec!["github".into()],
                        ..Default::default()
                    },
                    writes: vec!["tasks.create".into()],
                    ..sandbox_def("x")
                },
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    assert_ne!(
        f.service.effective_access(&me, "L-1").await.unwrap().digest,
        a.digest
    );
}

#[tokio::test]
async fn publish_needs_the_matching_digest_and_a_person() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("Work.")).await;
    let me = f.cx(member(1));
    let wrong = f
        .service
        .publish(
            &me,
            "L-1",
            PublishLoop {
                access_digest: "0".repeat(64),
            },
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(wrong, LoopsError::AccessChanged);
    let access = f.service.effective_access(&me, "L-1").await.unwrap();
    let input = || PublishLoop {
        access_digest: access.digest.clone(),
    };
    // An agent never publishes, even with the right digest.
    assert_eq!(
        f.service
            .publish(&f.agent_cx(1, AgentKind::Thread), "L-1", input(), None)
            .await
            .unwrap_err(),
        LoopsError::Forbidden
    );
    // Neither does someone else's member.
    assert_eq!(
        f.service
            .publish(&f.cx(member(2)), "L-1", input(), None)
            .await
            .unwrap_err(),
        LoopsError::NotOwner
    );
    assert_eq!(f.events_of("loops.loop.version_published").await.len(), 0);
    let published = f.service.publish(&me, "L-1", input(), None).await.unwrap();
    assert_eq!(published.status, LoopStatus::Active);
    assert_eq!(
        (published.current_version, published.draft_version),
        (Some(1), None)
    );
    let events = f.events_of("loops.loop.version_published").await;
    assert_eq!(events.len(), 1);
    let payload: Value = events[0].get("payload");
    assert_eq!(payload["version"], 1);
    assert_eq!(payload["activated"], true);
    // With no draft there is nothing to publish.
    assert!(matches!(
        f.service
            .publish(&me, "L-1", input(), None)
            .await
            .unwrap_err(),
        LoopsError::Conflict(_)
    ));
}

#[tokio::test]
async fn publishing_supersedes_the_previous_version_and_keeps_the_status() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("One.")).await;
    f.publish("L-1").await;
    let me = f.cx(member(1));
    f.service
        .save_draft(
            &me,
            "L-1",
            SaveDraft {
                definition: sandbox_def("Two."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let l = f.publish_as(&me, "L-1").await.unwrap();
    assert_eq!((l.current_version, l.draft_version), (Some(2), None));
    let versions = f.service.list_versions(&me, "L-1").await.unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| (v.version, v.state))
            .collect::<Vec<_>>(),
        [(2, VersionState::Published), (1, VersionState::Superseded)]
    );
    let events = f.events_of("loops.loop.version_published").await;
    let second: Value = events[1].get("payload");
    assert_eq!(second["previous_version"], 1);
    assert_eq!(second["activated"], false);
    // A paused loop stays paused when a new version is published.
    f.service
        .pause(
            &me,
            "L-1",
            wrapt_loops_api::PauseLoop {
                reason: "Hold".into(),
                cancel_running: false,
            },
            None,
        )
        .await
        .unwrap();
    f.service
        .save_draft(
            &me,
            "L-1",
            SaveDraft {
                definition: sandbox_def("Three."),
                keep_unavailable_plugin_tools: false,
            },
            None,
        )
        .await
        .unwrap();
    let l = f.publish_as(&me, "L-1").await.unwrap();
    assert_eq!(l.status, LoopStatus::Paused);
    assert_eq!(l.current_version, Some(3));
}

#[tokio::test]
async fn an_unavailable_class_or_template_cannot_be_published() {
    let f = Fx::with_caps(wrapt_loops::Capabilities::default()).await;
    // sandbox without a host
    f.create("Sandbox", sandbox_def("x")).await;
    let err = f.publish_as(&f.cx(member(1)), "L-1").await.unwrap_err();
    assert_eq!(err.code(), "class_unavailable");
    assert!(err.to_string().contains("sandbox host"), "{err}");
    // agent without the AI service
    f.create(
        "Agent",
        LoopDefinition {
            class: Some(LoopClass::Agent),
            ..sandbox_def("x")
        },
    )
    .await;
    let err = f.publish_as(&f.cx(member(1)), "L-2").await.unwrap_err();
    assert_eq!(err.code(), "class_unavailable");
    assert!(err.to_string().contains("AI service"), "{err}");
    // a workflow template whose body is not registered
    f.create("Digest", digest_def()).await;
    let err = f.publish_as(&f.cx(member(1)), "L-3").await.unwrap_err();
    assert_eq!(err.code(), "class_unavailable");
    assert!(err.to_string().contains("workflow body"), "{err}");
    // a plugin template lacks its integration and the host
    f.create(
        "Triage",
        LoopDefinition {
            template: Some(super::support::TRIAGE.into()),
            ..Default::default()
        },
    )
    .await;
    let err = f.publish_as(&f.cx(member(1)), "L-4").await.unwrap_err();
    assert!(err.to_string().contains("integration acme"), "{err}");
    // Nothing became active and nothing was scheduled.
    let status: Vec<String> = sqlx::query_scalar("SELECT status FROM loops.loop ORDER BY number")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, ["draft", "draft", "draft", "draft"]);
    assert_eq!(f.events_of("loops.loop.version_published").await.len(), 0);
}

#[tokio::test]
async fn a_draft_with_empty_instructions_is_not_publishable() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("")).await;
    let err = f.publish_as(&f.cx(member(1)), "L-1").await.unwrap_err();
    assert_eq!(pointers(&err), ["/definition/instructions"]);
}

#[tokio::test]
async fn templates_report_availability() {
    let f = Fx::new().await;
    let all = f.service.templates(&f.cx(member(1))).await.unwrap();
    assert_eq!(
        all.iter()
            .map(|t| (t.id.as_str(), t.available))
            .collect::<Vec<_>>(),
        [
            ("campaigns_lead_routing", true),
            // The fixture registers no Campaigns pacing body.
            ("campaigns_pacing_digest", false),
            ("campaigns_partner_pipeline", true),
            ("campaigns_readout_draft", true),
            ("weekly_digest", true),
            (super::support::TRIAGE, true)
        ]
    );
    let f = Fx::with_caps(wrapt_loops::Capabilities::default()).await;
    let all = f.service.templates(&f.cx(member(1))).await.unwrap();
    let by = |id: &str| all.iter().find(|t| t.id == id).unwrap();
    let triage = by(super::support::TRIAGE);
    assert!(!triage.available);
    assert_eq!(triage.missing, ["integration acme", "sandbox host"]);
    assert_eq!(
        triage.available_in.as_deref(),
        Some("With the Acme connection and sandbox threads")
    );
    let digest = by("weekly_digest");
    assert!(!digest.available);
    assert_eq!(digest.missing, ["workflow body"]);
    assert_eq!(
        by("campaigns_readout_draft").missing,
        ["AI service"],
        "the module is live; only the AI service is missing"
    );
    assert_eq!(digest.inputs.len(), 3);
    assert!(digest.inputs[0].required);
}

#[tokio::test]
async fn preview_schedule_gives_the_next_five_fires() {
    let f = Fx::new().await;
    let me = f.cx(member(1));
    let fires = f
        .service
        .preview_schedule(
            &me,
            wrapt_loops_api::PreviewSchedule {
                cron: "0 8 * * 1".into(),
                timezone: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(fires.len(), 5);
    assert!(fires.windows(2).all(|w| w[0] < w[1]));
    // 2026-10-26 is a Monday.
    assert_eq!(fires[0].to_string(), "2026-10-26T08:00:00Z");
    // DST: Berlin leaves summer time on 2026-10-25 (3:00 -> 2:00); 03:30 fires once, on the day.
    let berlin = f
        .service
        .preview_schedule(
            &me,
            wrapt_loops_api::PreviewSchedule {
                cron: "30 2 * * *".into(),
                timezone: Some("Europe/Berlin".into()),
            },
        )
        .await
        .unwrap();
    assert_eq!(berlin.len(), 5);
    let bad = f
        .service
        .preview_schedule(
            &me,
            wrapt_loops_api::PreviewSchedule {
                cron: "x".into(),
                timezone: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&bad), ["/cron"]);
    let bad_zone = f
        .service
        .preview_schedule(
            &me,
            wrapt_loops_api::PreviewSchedule {
                cron: "0 8 * * 1".into(),
                timezone: Some("Nowhere/Land".into()),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(pointers(&bad_zone), ["/timezone"]);
}

#[tokio::test]
async fn the_kill_switch_stops_every_method_first() {
    let f = Fx::new().await;
    f.create("Fictional", sandbox_def("x")).await;
    f.gate(false).await;
    let me = f.cx(member(1));
    let disabled = LoopsError::Disabled;
    assert_eq!(f.service.get(&me, "L-1").await.unwrap_err(), disabled);
    assert_eq!(
        f.service.list(&me, ListLoops::default()).await.unwrap_err(),
        disabled
    );
    assert_eq!(
        f.service
            .create(
                &me,
                CreateLoop {
                    project: None,
                    name: "x".into(),
                    task_ref: None,
                    definition: sandbox_def("x"),
                    keep_unavailable_plugin_tools: false,
                }
            )
            .await
            .unwrap_err(),
        disabled
    );
    assert_eq!(
        f.service.effective_access(&me, "L-1").await.unwrap_err(),
        disabled
    );
    assert_eq!(f.service.templates(&me).await.unwrap_err(), disabled);
    assert_eq!(
        f.service.resume(&me, "L-1", None).await.unwrap_err(),
        disabled
    );
    assert_eq!(
        f.service.unfreeze_all(&f.admin_cx()).await.unwrap_err(),
        disabled
    );
    f.gate(true).await;
    assert!(f.service.get(&me, "L-1").await.is_ok());
}
