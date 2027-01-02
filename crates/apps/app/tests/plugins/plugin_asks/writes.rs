//! What a program changes: proposals, items in Inboxes and its own setting.

use serde_json::{Value, json};
use uuid::Uuid;

use super::world::{ALL, Program, Who, World};
use crate::support::mcp::{AgentProfile, agent_with};
use crate::support::{MAYA, TOM};

fn rename(task: &str, key: &str) -> Value {
    json!({
        "kind": "tasks.update", "target_ref": task, "idempotency_key": key,
        "payload": {"base_version": 1, "patch": {"title": "Another title"}},
    })
}

/// The files that are still there, by name.
const FILES: &str = "SELECT count(*) FROM files.object WHERE status = 'ready' AND filename = ";

#[tokio::test]
async fn a_plugin_deletes_only_files_of_its_own_records() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let tom = w.cx(TOM).await;
    let (one, other) = (w.task("One", "here").await, w.task("Other", "here").await);
    let note = w.note("Plans", "here").await;
    w.file("tasks", "task", (&one.0, one.1), "one.pdf").await;
    w.file("tasks", "task", (&other.0, other.1), "other.pdf")
        .await;
    w.file("notes", "note", (&note.0, note.1), "note.pdf").await;
    let id = async |name: &str| -> Uuid {
        sqlx::query_scalar("SELECT id FROM files.object WHERE filename = $1")
            .bind(name)
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap()
    };
    let there = async |name: &str| w.count(&format!("{FILES}'{name}'")).await == 1;
    let (of_other, of_note) = (id("other.pdf").await, id("note.pdf").await);

    sqlx::query("UPDATE files.object SET purpose = 'image' WHERE filename <> 'one.pdf'")
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    let image = async |file: Uuid, owner: &str, filename: &str| {
        let question = json!({"file": file, "owner": owner, "filename": filename});
        program
            .ok(Who::Itself, "record-files/is_image_of", question)
            .await
    };
    assert_eq!(image(of_other, &other.0, "other.pdf").await, true);
    assert_eq!(image(of_other, &one.0, "other.pdf").await, false);
    assert_eq!(image(of_note, &note.0, "note.pdf").await, false, "a note's");

    // It is the plugin's own work, whoever asked it for something.
    let owners = json!({"owners": [one.1, note.1]});
    let done = program.ok(Who::Asking(&tom), "record-files/erase", owners);
    assert_eq!(done.await["erased"], 1);
    assert!(!there("one.pdf").await);
    assert!(there("other.pdf").await && there("note.pdf").await);
    for (file, erased) in [(of_note, 0), (of_other, 1), (of_other, 1)] {
        let question = json!({"file": file});
        let done = program.ok(Who::Itself, "record-files/retire", question);
        assert_eq!(done.await["erased"], erased);
    }
    assert!(there("note.pdf").await && !there("other.pdf").await);

    let many: Vec<Uuid> = (0..101).map(|_| Uuid::now_v7()).collect();
    let path = "record-files/erase";
    let error = program.error(Who::Itself, path, json!({"owners": many}));
    assert!(error.await.contains("100 records"));
}

const PROPOSALS: &str = "SELECT count(*) FROM shell.proposal";

#[tokio::test]
async fn a_proposal_names_the_plugin_and_waits_for_a_person() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let tom = w.cx(TOM).await;
    let (here, _) = w.task("Here", "here").await;
    for (who, key) in [(Who::Asking(&tom), "asking"), (Who::Named(&tom), "named")] {
        let draft = json!({"draft": rename(&here, key)});
        let made = program.ok(who, "proposals/submit", draft).await;
        let proposal = &made["proposal"];
        let by = json!({"type": "integration", "user_id": TOM, "integration": "plugin:tasks"});
        assert_eq!(proposal["proposer"], by, "{key}: {made}");
        assert_eq!(proposal["state"], "pending", "{key}");
        assert_eq!(proposal["reviewers"], json!([TOM]), "{key}");
        // The plugin reads it again, for Tom.
        let question = json!({"key": proposal["key"]});
        let found = program.ok(Who::Named(&tom), "proposals/get", question);
        assert_eq!(found.await["id"], proposal["id"]);
    }
    let draft = json!({"draft": rename(&here, "gate")});
    let waits = program.ok(Who::Asking(&tom), "proposals/gate", draft).await;
    assert!(waits["proposed"].is_string(), "{waits}");
    let title = "SELECT count(*) FROM tasks.task WHERE title = 'Here'";
    assert_eq!(w.count(title).await, 1);

    // Nobody stands behind the plugin's own proposal, so it says who decides.
    let draft = json!({"draft": rename(&here, "alone")});
    let error = program.error(Who::Itself, "proposals/submit", draft.clone());
    let error = error.await;
    assert!(error.contains("name a reviewer"), "{error}");
    let mut named = draft;
    named["draft"]["reviewers"] = json!([MAYA]);
    let made = program.ok(Who::Itself, "proposals/submit", named).await;
    assert_eq!(made["proposal"]["proposer"]["integration"], "plugin:tasks");
    assert_eq!(made["proposal"]["state"], "pending");
}

#[tokio::test]
async fn a_proposal_changes_only_what_the_caller_and_the_plugin_may() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (there, _) = w.task("There", "there").await;
    let draft = json!({"draft": rename(&there, "x")});
    for who in [Who::Asking(&tom), Who::Named(&tom)] {
        let error = program.error(who, "proposals/submit", draft.clone());
        let error = error.await;
        assert!(!error.contains("There"), "{error}");
    }
    for kind in ["notes.edit", "crm.update", "tasksx.update"] {
        let mut foreign = draft.clone();
        foreign["draft"]["kind"] = json!(kind);
        for path in ["proposals/submit", "proposals/gate"] {
            let error = program.error(Who::Asking(&maya), path, foreign.clone());
            let error = error.await;
            assert!(error.contains("does not belong to this plugin"), "{error}");
        }
    }
    assert_eq!(w.count(PROPOSALS).await, 0);

    // A proposal of somebody else's kind is not there for the plugin.
    let made = program.ok(Who::Asking(&maya), "proposals/submit", draft);
    let made = made.await["proposal"].clone();
    let question = json!({"key": made["key"]});
    sqlx::query("UPDATE shell.proposal SET kind = 'notes.edit'")
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    let error = program.error(Who::Asking(&maya), "proposals/get", question);
    let error = error.await;
    assert!(error.contains("not_found"), "{error}");
}

/// What an agent may do without a review is for that agent while it works, and not for a plugin
/// that remembers its name.
#[tokio::test]
async fn only_an_agent_that_asks_writes_without_a_review() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (here, _) = w.task("Here", "here").await;
    let profile = |mode: &str| AgentProfile {
        toolsets: &["core"],
        scopes: &["tasks:read", "tasks:write", "review:write"],
        data_classes: &[],
        resource_limit: None,
        policies: json!({"tasks:write": {"mode": mode}}),
    };
    let name = async |mode: &str, sandbox: &str| {
        let agent = agent_with(&w.api.t, TOM, sandbox, profile(mode)).await;
        let agent = json!({
            "kind": "thread", "ref": "TH-1", "grant_id": agent.grant_id, "provider": "claude_code",
        });
        let actor = json!({"type": "agent", "user_id": TOM, "agent": agent});
        let stored = json!({"stored": {"actor": actor, "correlation_id": null}});
        let (status, found) = program.ask(Who::Itself, "actor/resolve", stored).await;
        assert_eq!(status, 200, "{found}");
        found["active"].as_str().unwrap().to_owned()
    };
    let text = name("deny", "sb-fictional-2").await;
    let draft = json!({"draft": rename(&here, "denied")});
    let denied = program.ok(Who::Text(&text), "proposals/gate", draft).await;
    assert_eq!(denied, "denied");

    let text = &*name("direct", "sb-fictional-1").await;
    let draft = json!({"draft": rename(&here, "named")});
    let waits = program.ok(Who::Text(text), "proposals/gate", draft).await;
    assert!(waits["proposed"].is_string(), "{waits}");

    let clock: std::sync::Arc<dyn wrapt_core::Clock> = w.api.t.clock.clone();
    let cx = program.opened(text).ctx(clock).unwrap();
    let draft = json!({"draft": rename(&here, "asks")});
    let done = program.ok(Who::Asking(&cx), "proposals/gate", draft).await;
    assert!(done["applied"].is_object(), "{done}");
    let by = "SELECT count(*) FROM shell.proposal WHERE proposer->>'type' = 'agent'";
    assert_eq!(w.count(by).await, 1);

    // An agent whose changes need a review gets one, also while it is asking.
    let (other, _) = w.task("Other", "here").await;
    let text = name("review", "sb-fictional-3").await;
    let clock: std::sync::Arc<dyn wrapt_core::Clock> = w.api.t.clock.clone();
    let cx = program.opened(&text).ctx(clock).unwrap();
    let draft = json!({"draft": rename(&other, "reviewed")});
    let waits = program.ok(Who::Asking(&cx), "proposals/gate", draft).await;
    assert!(waits["proposed"].is_string(), "{waits}");
}

fn item(type_id: &str, about: Option<&str>) -> Value {
    json!({
        "project_id": null, "type_id": type_id, "recipients": [TOM], "subject_ref": about,
        "source_ref": null, "title": "Look here", "body_md": "", "due_at": null,
        "group_vars": {}, "primary_action": "open", "dedupe_key": "k", "test": false,
    })
}

#[tokio::test]
async fn items_are_of_the_plugins_own_types_and_about_what_it_may_read() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (here, there) = (w.task("Here", "here").await, w.task("There", "there").await);
    let note = w.note("Plans", "here").await;
    let raise = async |who: Who<'_>, draft: Value| {
        let (status, answer) = program
            .ask(who, "inbox/raise", json!({"draft": draft}))
            .await;
        assert_eq!(status, 200, "{answer}");
        answer
    };
    let done = raise(Who::Itself, item("tasks.overdue", Some(&here.0))).await;
    assert_eq!(done["ok"]["raised"].as_array().unwrap().len(), 1, "{done}");
    // Tom cannot read it, so he does not hear of it.
    let done = raise(Who::Itself, item("tasks.overdue", Some(&there.0))).await;
    assert_eq!(done["ok"]["dropped"], json!([TOM]), "{done}");
    // The plugin has no permission for Notes, whoever it speaks for.
    for who in [Who::Itself, Who::Named(&maya), Who::Asking(&tom)] {
        let done = raise(who, item("tasks.overdue", Some(&note.0))).await;
        let error = done["error"].to_string();
        assert!(error.contains("cannot be read"), "{done}");
    }
    let mut elsewhere = item("tasks.overdue", None);
    elsewhere["project_id"] = json!(w.without);
    let done = raise(Who::Itself, elsewhere).await;
    assert!(done["error"].is_object(), "{done}");
    for foreign in ["mentions.mention", "tasks.nothing", "campaigns.overdue"] {
        let done = raise(Who::Asking(&maya), item(foreign, None)).await;
        let error = done["error"].to_string();
        assert!(error.contains("unknown_type"), "{foreign}: {done}");
        let end = json!({"type_id": foreign, "dedupe_key": "k"});
        let error = program.error(Who::Itself, "inbox/resolve", end).await;
        assert!(error.contains("unknown_type"), "{error}");
    }
    let by = "SELECT count(*) FROM shell.inbox_item WHERE state = 'open' \
              AND actor->>'integration' = 'plugin:tasks'";
    assert_eq!(w.count(by).await, 1);
    let end = json!({"type_id": "tasks.overdue", "dedupe_key": "k"});
    let ended = program.ok(Who::Itself, "inbox/resolve", end).await;
    assert_eq!((ended, w.count(by).await), (json!(1), 0));
}

/// The answer of Wrapt can get lost after the work is done.
#[tokio::test]
async fn a_repeat_with_the_same_key_changes_nothing() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (here, _) = w.task("Here", "here").await;
    // Without a word of its own that would make two of them one item.
    let drafted = |about: Option<&str>| {
        let mut draft = item("tasks.overdue", about);
        draft["dedupe_key"] = Value::Null;
        json!({ "draft": draft })
    };
    let raise = async |key: Option<&str>, about: Option<&str>| {
        let draft = drafted(about);
        let asked = program.ask_with(key, Who::Itself, "inbox/raise", draft);
        asked.await
    };
    let items = async || w.count("SELECT count(*) FROM shell.inbox_item").await;
    let first = raise(Some("a"), Some(&here)).await;
    assert_eq!(first.0, 200, "{}", first.1);
    assert_eq!(first.1["ok"]["raised"][0]["kind"], "created", "{}", first.1);
    assert_eq!(raise(Some("a"), Some(&here)).await, first);
    assert_eq!(items().await, 1);
    // Another key, and the same key for something else, are calls of their own.
    assert_ne!(raise(Some("b"), Some(&here)).await, first);
    assert_ne!(raise(Some("a"), None).await, first);
    assert_eq!(items().await, 3);
    let tom = w.cx(TOM).await;
    let draft = drafted(Some(&here));
    let asked = program.ask_with(Some("a"), Who::Asking(&tom), "inbox/raise", draft);
    assert_ne!(asked.await, first, "somebody else");

    let (status, why) = raise(None, Some(&here)).await;
    assert_eq!(
        (status, &why["code"]),
        (428, &json!("precondition_required"))
    );
    let question = json!({"ids": []});
    let asked = program.ask_with(None, Who::Itself, "contract/boards/list", question);
    let (status, why) = asked.await;
    assert_eq!(
        (status, &why["code"]),
        (428, &json!("precondition_required"))
    );
    assert_eq!(items().await, 4);

    // A proposal is kept with the key that its draft has.
    let draft = json!({"draft": rename(&here, "same")});
    for path in ["proposals/submit", "proposals/gate"] {
        for _ in 0..2 {
            program.ok(Who::Asking(&tom), path, draft.clone()).await;
            assert_eq!(w.count(PROPOSALS).await, 1, "{path}");
        }
    }
}

#[tokio::test]
async fn an_event_brings_items_about_what_the_plugin_may_read() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let here = w.task("Here", "here").await;
    let note = w.note("Plans", "here").await;
    let event = |drafts: Vec<Value>, ends: Value| {
        json!({
            "event": {
                "id": Uuid::now_v7(), "event_type": "tasks.task.overdue",
                "occurred_at": "2026-10-20T12:00:00Z",
                "actor": {"type": "user", "user_id": MAYA}, "subject_ref": here.0,
            },
            "drafts": drafts, "ends": ends,
        })
    };
    let path = "inbox/on_event";
    let drafts = vec![
        item("tasks.overdue", Some(&here.0)),
        item("tasks.suggested", Some(&note.0)),
    ];
    let asked = event(drafts, json!([]));
    let done = program.ok(Who::Itself, path, asked.clone()).await;
    assert_eq!(done["raised"].as_array().unwrap().len(), 1, "{done}");
    assert_eq!(done["dropped"], json!([TOM]), "{done}");
    let items = "SELECT count(*) FROM shell.inbox_item";
    assert_eq!(w.count(items).await, 1);
    program.ok(Who::Itself, path, asked).await;
    assert_eq!(w.count(items).await, 1);

    for (drafts, ends) in [
        (vec![item("mentions.mention", None)], json!([])),
        (vec![], json!(["mentions.mention"])),
    ] {
        let error = program.error(Who::Itself, path, event(drafts, ends)).await;
        assert!(error.contains("unknown_type"), "{error}");
    }
    let many = vec![item("tasks.overdue", Some(&here.0)); 51];
    let error = program.error(Who::Itself, path, event(many, json!([])));
    assert!(error.await.contains("too_large"));
}

#[tokio::test]
async fn a_plugin_writes_its_own_setting() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let tom = w.cx(TOM).await;
    let people = json!({"people": {"maya-example": "@maya"}});
    let change = json!({"key": "tasks.github", "patch": people});
    let (status, now) = program
        .ask(Who::Asking(&tom), "settings/write", change)
        .await;
    assert_eq!((status, &now["people"]), (200, &people["people"]), "{now}");
    let by = "SELECT count(*) FROM settings.value WHERE key = 'tasks.github' \
              AND updated_by->>'integration' = 'plugin:tasks'";
    assert_eq!(w.count(by).await, 1);

    let bad = json!({"key": "tasks.github", "patch": {"people": {"maya-example": 5}}});
    let refused = program.refused(Who::Itself, "settings/write", bad).await;
    assert_eq!(refused, (422, "validation_failed".to_owned()));
    for key in [
        "projects.isolation",
        "tasks.other",
        "plugins.allow_local_sources",
    ] {
        let change = json!({"key": key, "patch": true});
        let refused = program.refused(Who::Itself, "settings/write", change).await;
        assert_eq!(refused, (403, "forbidden".to_owned()), "{key}");
    }
}
