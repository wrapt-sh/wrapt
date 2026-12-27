//! Tasks' C15 privacy handler (SV7 G5, plan D3, D5, D6, D11 "tasks"): every text column is
//! redacted without events, subscriptions are the subject's own records, held tasks are
//! retained, exports carry the task's ACL, code links go through the handler, and the trash and
//! description-history rules run through `expire`.
use super::support::{github::G, jobs::expire, *};
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Clock as _;
use wrapt_privacy_api::{
    EraseAction, EraseMode, EraseReport, LegalHolds, PrivacyCtx, PrivacyError, PrivacyHandler,
    RowVisibility, SubjectIdentifiers, SubjectKind,
};
use wrapt_tasks::{TasksPrivacy, privacy_entry};

const NAME: &str = "Rowan Vale";
const EMAIL: &str = "rowan.vale@wrapt.example";
const HANDLE: &str = "@rowan";

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s.emails = vec![EMAIL.to_owned()];
    s.names = vec![NAME.to_owned()];
    s.handles = vec![HANDLE.to_owned()];
    s.normalized()
}

fn handler(f: &Fx) -> TasksPrivacy {
    TasksPrivacy::new(f.deps.clone())
}

fn pcx(f: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("tasks", f.clock.clone(), holds, None)
}

fn entry_of(report: &EraseReport, store: &str, action: &EraseAction) -> u64 {
    report
        .entries
        .iter()
        .find(|e| e.store == store && &e.action == action)
        .map_or(0, |e| e.count)
}

fn held() -> EraseAction {
    EraseAction::Retained {
        reason: "legal hold".to_owned(),
    }
}

/// A task whose every text column names the subject.
async fn personal_task(f: &Fx, title: &str) -> wrapt_tasks_api::Task {
    let task = f
        .service
        .create(&f.cx(member(1)), create(title))
        .await
        .unwrap();
    sqlx::query(
        "UPDATE tasks.task SET description_md = $2, source_excerpt = $3, suggestion = $4, \
         source_meta = $5, custom = $6 WHERE id = $1",
    )
    .bind(task.id.as_uuid())
    .bind(format!("Ask {NAME} about {HANDLE}"))
    .bind(format!("From {EMAIL}"))
    .bind(json!({"reason": format!("{NAME} proposed it"), "assignee_hint": user(2)}))
    .bind(json!({"from": {"name": NAME, "list": [EMAIL]}, "n": 4}))
    .bind(json!({"note": format!("owner {HANDLE}")}))
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("INSERT INTO tasks.description_history (task_id, rev, markdown, created_at) VALUES ($1, 0, $2, $3)")
        .bind(task.id.as_uuid())
        .bind(format!("Older text by {NAME}"))
        .bind(f.clock.now())
        .execute(f.test.admin())
        .await
        .unwrap();
    task
}

type Texts = (
    String,
    String,
    Option<String>,
    Option<Value>,
    Option<Value>,
    Value,
    i64,
);

async fn texts(f: &Fx, id: Uuid) -> Texts {
    sqlx::query_as(
        "SELECT title, description_md, source_excerpt, suggestion, source_meta, custom, version \
         FROM tasks.task WHERE id = $1",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn history(f: &Fx, id: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT markdown FROM tasks.description_history WHERE task_id = $1 ORDER BY rev",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn graph_title(f: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn counts(f: &Fx) -> (i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM events.outbox), (SELECT count(*) FROM events.activity)",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn every_text_column_and_the_graph_title_are_redacted_without_events() {
    let f = Fx::new().await;
    let task = personal_task(&f, &format!("Call {NAME} back")).await;
    let other = f
        .service
        .create(&f.cx(member(1)), create("Nothing personal"))
        .await
        .unwrap();
    let (_, _, _, _, _, _, version) = texts(&f, task.id.as_uuid()).await;
    let before = counts(&f).await;

    let report = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();

    let (title, description, excerpt, suggestion, meta, custom, after) =
        texts(&f, task.id.as_uuid()).await;
    assert_eq!(title, "Call [erased] back");
    assert_eq!(description, "Ask [erased] about [erased]");
    assert_eq!(excerpt.as_deref(), Some("From [erased]"));
    assert_eq!(
        suggestion,
        Some(json!({"reason": "[erased] proposed it", "assignee_hint": user(2)}))
    );
    assert_eq!(
        meta,
        Some(json!({"from": {"name": "[erased]", "list": ["[erased]"]}, "n": 4}))
    );
    assert_eq!(custom, json!({"note": "owner [erased]"}));
    assert_eq!(after, version + 1);
    assert_eq!(
        history(&f, task.id.as_uuid()).await,
        ["Older text by [erased]"]
    );
    assert_eq!(
        graph_title(&f, task.id.as_uuid()).await,
        "Call [erased] back"
    );
    // The untouched task keeps its version and title.
    assert_eq!(texts(&f, other.id.as_uuid()).await.6, 1);
    assert_eq!(
        graph_title(&f, other.id.as_uuid()).await,
        "Nothing personal"
    );
    // An event diff would carry the old text again: nothing is emitted, no activity is written.
    assert_eq!(counts(&f).await, before);
    assert_eq!(entry_of(&report, "tasks.task", &EraseAction::Redacted), 1);
    assert_eq!(
        entry_of(&report, "tasks.description_history", &EraseAction::Redacted),
        1
    );
    // A re-run finds nothing.
    let again = handler(&f)
        .erase(
            &pcx(&f, LegalHolds::empty()),
            &subject(2),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

#[tokio::test]
async fn subscriptions_and_tool_requests_are_deleted_in_delete_mode_and_kept_otherwise() {
    let f = Fx::new().await;
    let task = f
        .service
        .create(&f.cx(member(1)), create("Shared work"))
        .await
        .unwrap();
    for n in [2, 3] {
        sqlx::query(
            "INSERT INTO tasks.subscription (task_id, user_id, reason) VALUES ($1, $2, 'watching')",
        )
        .bind(task.id.as_uuid())
        .bind(user(n).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO tasks.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) \
             VALUES ($1, 'k', 'tasks.create', 'h', '{}', now())",
        )
        .bind(format!("agent:fx:{}", user(n)))
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let subscribed = |n: u128| {
        let f = &f;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM tasks.subscription WHERE user_id = $1",
            )
            .bind(user(n).as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap()
        }
    };
    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());
    let kept = h
        .erase(&cx, &subject(2), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!((subscribed(2).await, subscribed(3).await), (1, 1));
    assert_eq!(
        entry_of(&kept, "tasks.subscription", &EraseAction::Deleted),
        0
    );

    let report = h.erase(&cx, &subject(2), EraseMode::Delete).await.unwrap();
    assert_eq!((subscribed(2).await, subscribed(3).await), (0, 1));
    assert_eq!(
        entry_of(&report, "tasks.subscription", &EraseAction::Deleted),
        1
    );
    assert_eq!(
        entry_of(&report, "tasks.tool_request", &EraseAction::Deleted),
        1
    );
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.tool_request")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 1);
}

#[tokio::test]
async fn a_held_task_is_retained_and_reported() {
    let f = Fx::new().await;
    let held_task = personal_task(&f, &format!("Held: {NAME}")).await;
    let free = personal_task(&f, &format!("Free: {NAME}")).await;
    let holds = LegalHolds::new([held_task.id.as_uuid()]);
    let report = handler(&f)
        .erase(&pcx(&f, holds), &subject(2), EraseMode::Delete)
        .await
        .unwrap();
    let (title, description, ..) = texts(&f, held_task.id.as_uuid()).await;
    assert_eq!(title, format!("Held: {NAME}"));
    assert!(description.contains(NAME));
    assert_eq!(
        history(&f, held_task.id.as_uuid()).await,
        [format!("Older text by {NAME}")]
    );
    assert_eq!(
        graph_title(&f, held_task.id.as_uuid()).await,
        format!("Held: {NAME}")
    );
    assert_eq!(texts(&f, free.id.as_uuid()).await.0, "Free: [erased]");
    assert_eq!(entry_of(&report, "tasks.task", &held()), 1);
    assert_eq!(entry_of(&report, "tasks.task", &EraseAction::Redacted), 1);
    assert_eq!(entry_of(&report, "tasks.description_history", &held()), 1);
}

#[tokio::test]
async fn export_rows_carry_the_acl_of_tasks_the_subject_created_or_is_assigned() {
    let f = Fx::new().await;
    let cx2 = f.cx(member(2));
    let made: wrapt_tasks_api::Task = f
        .service
        .create(
            &cx2,
            serde_json::from_value(json!({
                "title": "Restricted plan", "type": "dev", "visibility": "restricted",
                "principals": [user(2), user(1)]
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    let assigned = f
        .service
        .create(
            &f.cx(member(1)),
            serde_json::from_value(
                json!({"title": "Assigned to two", "type": "dev", "assignee_id": user(2)}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let unrelated = f
        .service
        .create(&f.cx(member(1)), create("Not theirs"))
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET description_md = 'Written by two' WHERE id = $1")
        .bind(made.id.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE tasks.task SET description_md = 'Written by one' WHERE id = $1")
        .bind(assigned.id.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    // Assigning already subscribed user 2; make sure of it either way.
    sqlx::query("INSERT INTO tasks.subscription (task_id, user_id, reason) VALUES ($1, $2, 'watching') ON CONFLICT DO NOTHING")
        .bind(assigned.id.as_uuid())
        .bind(user(2).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();

    let h = handler(&f);
    let cx = pcx(&f, LegalHolds::empty());
    let found = h.find(&cx, &subject(2)).await.unwrap();
    let get = |store: &str, relation: &str| {
        found
            .iter()
            .find(|x| x.store == store && x.relation == relation)
            .map_or(0, |x| x.count)
    };
    assert_eq!(get("tasks.task", "created_by"), 1);
    assert_eq!(get("tasks.task", "assignee"), 1);
    // Creating and being assigned both subscribe the person.
    assert_eq!(get("tasks.subscription", "subscriber"), 2);

    let bundle = h.export(&cx, &subject(2)).await.unwrap();
    assert_eq!(bundle.module, "tasks");
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "tasks.task")
        .unwrap();
    assert_eq!(section.rows.len(), 2);
    let row = |key: &str| {
        section
            .rows
            .iter()
            .find(|r| r.data["ref"] == key)
            .unwrap_or_else(|| panic!("no row for {key}"))
    };
    let mine = row(&made.key);
    let acl = mine.acl.as_ref().unwrap();
    assert_eq!(acl.visibility, RowVisibility::Restricted);
    assert!(
        acl.principals.contains(&user(1).as_uuid()) && acl.principals.contains(&user(2).as_uuid())
    );
    assert_eq!(mine.data["title"], "Restricted plan");
    assert_eq!(mine.data["description_md"], "Written by two");
    let theirs = row(&assigned.key);
    assert_eq!(theirs.acl.as_ref().unwrap().visibility, RowVisibility::Org);
    assert!(
        theirs.data.get("description_md").is_none_or(Value::is_null),
        "a description the subject did not author is not exported"
    );
    assert!(section.rows.iter().all(|r| r.data["ref"] != unrelated.key));
    let subs = bundle
        .sections
        .iter()
        .find(|s| s.store == "tasks.subscription")
        .unwrap();
    assert_eq!(subs.rows.len(), 2);
    assert!(subs.rows.iter().all(|r| r.acl.is_some()));
}

#[tokio::test]
async fn export_rows_list_every_class_of_the_tasks_graph_entity() {
    let f = Fx::new().await;
    let task = f
        .service
        .create(&f.cx(member(2)), create("Revenue and CRM plan"))
        .await
        .unwrap();
    let plain = f
        .service
        .create(&f.cx(member(2)), create("Plain plan"))
        .await
        .unwrap();
    // The entity needs two classes at once (ADR-0009 multi-class entities).
    sqlx::query(
        "UPDATE graph.entity SET data_class = 'revenue', data_classes = ARRAY['revenue', 'crm.pii'] \
         WHERE id = $1",
    )
    .bind(task.id.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();

    let bundle = handler(&f)
        .export(&pcx(&f, LegalHolds::empty()), &subject(2))
        .await
        .unwrap();
    for store in ["tasks.task", "tasks.subscription"] {
        let section = bundle.sections.iter().find(|s| s.store == store).unwrap();
        let classes = |key: &str| {
            let row = section
                .rows
                .iter()
                .find(|r| r.data["ref"] == key)
                .unwrap_or_else(|| panic!("no {store} row for {key}"));
            let mut classes = row.acl.as_ref().unwrap().data_classes.clone();
            classes.sort_by_key(|c| c.as_str());
            classes
        };
        assert_eq!(
            classes(&task.key),
            [DataClass::CrmPii, DataClass::Revenue],
            "{store}"
        );
        assert!(classes(&plain.key).is_empty(), "{store}");
    }
}

async fn grant_settings_audit(g: &G) {
    // The composition root owns deploy-time grants; reproduce the settings audit grant here.
    sqlx::raw_sql("GRANT USAGE ON SCHEMA audit TO harness_settings; GRANT INSERT ON audit.entry TO harness_settings")
        .execute(g.fx.test.admin())
        .await
        .unwrap();
}

/// Two tasks with a PR by a mapped login, one by a stranger.
async fn code_link_world() -> G {
    let g = G::new().await;
    g.set_people(json!({"people": {"maya-example": "@user1", "mo-example": "@user2"}}))
        .await;
    for (title, number, login) in [
        ("Mapped one", 1, "Maya-Example"),
        ("Mapped two", 2, "maya-example"),
        ("Stranger", 3, "stranger-example"),
    ] {
        let task = g.task(title).await;
        g.send(
            "pr_opened",
            &[&task.key],
            json!({"number": number, "author_login": login}),
        )
        .await;
    }
    g
}

async fn authors(g: &G) -> Vec<Option<String>> {
    sqlx::query("SELECT author_login FROM tasks.code_link ORDER BY number")
        .fetch_all(g.fx.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| r.get("author_login"))
        .collect()
}

fn only_user(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s
}

#[tokio::test]
async fn find_and_export_return_the_code_links_of_the_mapped_login_only() {
    let g = code_link_world().await;
    let h = handler(&g.fx);
    let cx = pcx(&g.fx, LegalHolds::empty());
    let count = |found: &[wrapt_privacy_api::Finding]| {
        found
            .iter()
            .find(|x| x.store == "tasks.code_link")
            .map_or(0, |x| x.count)
    };
    assert_eq!(count(&h.find(&cx, &only_user(1)).await.unwrap()), 2);
    assert_eq!(count(&h.find(&cx, &only_user(2)).await.unwrap()), 0);
    assert_eq!(count(&h.find(&cx, &only_user(5)).await.unwrap()), 0);
    // Handles in the identifiers resolve the same logins, even without a user id.
    let mut by_handle = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    by_handle.handles = vec!["@user1".to_owned()];
    assert_eq!(count(&h.find(&cx, &by_handle).await.unwrap()), 2);

    let bundle = h.export(&cx, &only_user(1)).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "tasks.code_link")
        .unwrap();
    assert_eq!(section.rows.len(), 2);
    let row = &section.rows[0];
    assert_eq!(row.data["repo_full_name"], "acme-example/app");
    assert!(
        row.data["author_login"]
            .as_str()
            .unwrap()
            .eq_ignore_ascii_case("maya-example")
    );
    assert!(row.acl.is_some(), "a link carries its task's ACL");
    // No title, branch or url: those are task content.
    let text = serde_json::to_string(&bundle).unwrap();
    assert!(!text.contains("Add widget") && !text.contains("maya/widget"));
}

#[tokio::test]
async fn erase_nulls_the_author_and_forgets_the_mapping_after_the_commit() {
    let g = code_link_world().await;
    grant_settings_audit(&g).await;
    let h = handler(&g.fx);
    let cx = pcx(&g.fx, LegalHolds::empty());
    let report = h
        .erase(&cx, &only_user(1), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "tasks.code_link", &EraseAction::Redacted),
        2
    );
    assert_eq!(
        authors(&g).await,
        [None, None, Some("stranger-example".into())]
    );
    let after =
        g.fx.deps
            .settings
            .get(&wrapt_tasks::github::settings::GITHUB);
    assert!(!after.people.contains_key("maya-example"));
    assert_eq!(
        after.people.get("mo-example").map(String::as_str),
        Some("@user2")
    );
    // Nothing left to find, and a second erase is a no-op.
    assert!(
        h.find(&cx, &only_user(1))
            .await
            .unwrap()
            .iter()
            .all(|x| x.store != "tasks.code_link")
    );
    let again = h
        .erase(&cx, &only_user(1), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0, "{again:?}");
}

/// One PR by `login`, a login that is neither a handle nor in the `people` map.
async fn connected_only_world(login: &str) -> G {
    let g = G::new().await;
    let task = g.task("Connected only").await;
    g.send(
        "pr_opened",
        &[&task.key],
        json!({"number": 1, "author_login": login}),
    )
    .await;
    g
}

fn code_link_count(found: &[wrapt_privacy_api::Finding]) -> u64 {
    found
        .iter()
        .find(|x| x.store == "tasks.code_link")
        .map_or(0, |x| x.count)
}

#[tokio::test]
async fn a_login_known_only_through_the_github_user_connection_is_found_exported_and_erased() {
    let g = connected_only_world("Dev-Octocat").await;
    grant_settings_audit(&g).await;
    g.fx.github.set_user("dev-octocat", user(1).as_uuid());
    let h = handler(&g.fx);
    let cx = pcx(&g.fx, LegalHolds::empty());
    assert_eq!(
        code_link_count(&h.find(&cx, &only_user(1)).await.unwrap()),
        1
    );
    assert_eq!(
        code_link_count(&h.find(&cx, &only_user(2)).await.unwrap()),
        0
    );
    let bundle = h.export(&cx, &only_user(1)).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "tasks.code_link")
        .unwrap();
    assert_eq!(section.rows.len(), 1);
    let report = h
        .erase(&cx, &only_user(1), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        entry_of(&report, "tasks.code_link", &EraseAction::Redacted),
        1
    );
    assert_eq!(authors(&g).await, [None]);
}

#[tokio::test]
async fn connection_and_people_logins_are_united_and_a_gone_connection_falls_back_to_the_map() {
    let g = code_link_world().await;
    grant_settings_audit(&g).await;
    // The same login both ways: counted once. A second, connected-only login joins it.
    g.fx.github.set_user("maya-example", user(1).as_uuid());
    g.fx.github.set_user("dev-octocat", user(1).as_uuid());
    let extra = g.task("Extra").await;
    g.send(
        "pr_opened",
        &[&extra.key],
        json!({"number": 4, "author_login": "dev-octocat"}),
    )
    .await;
    let h = handler(&g.fx);
    let cx = pcx(&g.fx, LegalHolds::empty());
    assert_eq!(
        code_link_count(&h.find(&cx, &only_user(1)).await.unwrap()),
        3
    );
    // A second subject with no connection and no mapping gets nothing and no error.
    assert_eq!(
        code_link_count(&h.find(&cx, &only_user(7)).await.unwrap()),
        0
    );

    // The connection is gone (a stub with no logins): the map alone still resolves.
    let g2 = code_link_world().await;
    let h2 = handler(&g2.fx);
    let cx2 = pcx(&g2.fx, LegalHolds::empty());
    assert_eq!(
        code_link_count(&h2.find(&cx2, &only_user(1)).await.unwrap()),
        2
    );
}

#[tokio::test]
async fn a_crash_between_the_commit_and_the_mapping_removal_is_repaired_by_a_rerun() {
    let g = code_link_world().await;
    grant_settings_audit(&g).await;
    let h = handler(&g.fx);
    let cx = pcx(&g.fx, LegalHolds::empty());
    h.erase(&cx, &only_user(1), EraseMode::Delete)
        .await
        .unwrap();
    // Put the mapping back, as if the removal never ran: the links are already nulled.
    g.set_people(json!({"people": {"maya-example": "@user1", "mo-example": "@user2"}}))
        .await;
    let rerun = h
        .erase(&cx, &only_user(1), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(rerun.total_changed(), 0);
    let people =
        g.fx.deps
            .settings
            .get(&wrapt_tasks::github::settings::GITHUB)
            .people;
    assert!(!people.contains_key("maya-example"), "{people:?}");
}

#[tokio::test]
async fn expire_purges_old_trash_and_history_but_skips_held_tasks() {
    let f = Fx::new().await;
    f.clock.set("2026-10-01T12:00:00Z".parse().unwrap());
    let cx = f.cx(member(1));
    let mut tasks = Vec::new();
    for title in ["Trash held", "Trash free", "Live held", "Live free"] {
        tasks.push(f.service.create(&cx, create(title)).await.unwrap());
    }
    f.service.delete(&cx, &tasks[0].key, None).await.unwrap();
    f.service.delete(&cx, &tasks[1].key, None).await.unwrap();
    for task in &tasks {
        sqlx::query("INSERT INTO tasks.description_history (task_id, rev, markdown, created_at) VALUES ($1, 0, 'old', $2), ($1, 1, 'new', $3)")
            .bind(task.id.as_uuid())
            .bind(f.clock.now())
            .bind("2026-12-30T12:00:00Z".parse::<wrapt_core::Timestamp>().unwrap())
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    f.clock.set("2027-01-01T12:00:00Z".parse().unwrap());
    let holds = LegalHolds::new([tasks[0].id.as_uuid(), tasks[2].id.as_uuid()]);

    let report = expire(&f, holds).await;

    let entry = |rule: &str| {
        report
            .entries
            .iter()
            .find(|e| e.rule == rule)
            .map_or(0, |e| e.deleted)
    };
    assert_eq!(entry("tasks.trash"), 1);
    // The purge took the free trashed task's history with it; only the live free task's old
    // revision is left for the pruning.
    assert_eq!(entry("tasks.description_history"), 1);
    let exists = |t: &wrapt_tasks_api::Task| {
        let (f, id) = (&f, t.id.as_uuid());
        async move {
            sqlx::query_scalar::<_, bool>("SELECT EXISTS(SELECT 1 FROM tasks.task WHERE id = $1)")
                .bind(id)
                .fetch_one(f.test.admin())
                .await
                .unwrap()
        }
    };
    assert!(exists(&tasks[0]).await, "a held task in the trash stays");
    assert!(!exists(&tasks[1]).await);
    assert!(exists(&tasks[2]).await && exists(&tasks[3]).await);
    // Old revisions go unless the task is held; the young one stays everywhere.
    for (i, task) in tasks.iter().enumerate() {
        let revs: Vec<i64> = sqlx::query_scalar(
            "SELECT rev FROM tasks.description_history WHERE task_id = $1 ORDER BY rev",
        )
        .bind(task.id.as_uuid())
        .fetch_all(f.test.admin())
        .await
        .unwrap();
        match i {
            0 | 2 => assert_eq!(revs, [0, 1], "task {i} is held"),
            1 => assert!(revs.is_empty(), "the purge removed its history"),
            _ => assert_eq!(revs, [1]),
        }
    }
    // Idempotent.
    let again = expire(
        &f,
        LegalHolds::new([tasks[0].id.as_uuid(), tasks[2].id.as_uuid()]),
    )
    .await;
    assert_eq!(again.total_deleted(), 0);
}

#[tokio::test]
async fn a_non_system_caller_is_refused() {
    let f = Fx::new().await;
    let h = handler(&f);
    let cx = PrivacyCtx {
        ctx: f.cx(member(1)),
        holds: LegalHolds::empty(),
        request: None,
    };
    let s = subject(2);
    assert_eq!(h.find(&cx, &s).await.unwrap_err(), PrivacyError::Forbidden);
    assert_eq!(
        h.export(&cx, &s).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    assert_eq!(
        h.erase(&cx, &s, EraseMode::Delete).await.unwrap_err(),
        PrivacyError::Forbidden
    );
    let cutoffs = super::support::jobs::cutoffs(&f, LegalHolds::empty());
    assert_eq!(
        h.expire(&cx, &cutoffs).await.unwrap_err(),
        PrivacyError::Forbidden
    );
}

#[tokio::test]
async fn the_entry_lists_every_table_and_the_two_sweeper_rules() {
    use wrapt_privacy_api::Enforcement;
    let f = Fx::new().await;
    let entry = privacy_entry(Arc::new(handler(&f)));
    let stores: Vec<&str> = entry
        .categories
        .iter()
        .flat_map(|c| c.stores.iter().copied())
        .chain(entry.not_personal.iter().copied())
        .collect();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT 'tasks.' || tablename FROM pg_tables \
         WHERE schemaname = 'tasks' AND tablename NOT LIKE '\\_%' ORDER BY 1",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(tables.len(), 18, "{tables:?}");
    for table in &tables {
        assert_eq!(
            stores.iter().filter(|s| **s == table).count(),
            1,
            "{table} is listed exactly once"
        );
    }
    let rule = |key: &str| {
        entry
            .retention
            .iter()
            .find(|r| r.key == key)
            .unwrap()
            .enforcement
    };
    assert!(matches!(rule("tasks.trash"), Enforcement::Sweeper));
    assert!(matches!(
        rule("tasks.description_history"),
        Enforcement::Sweeper
    ));
    assert!(matches!(
        rule("tasks.tool_request"),
        Enforcement::ModuleJob("tasks.housekeeping")
    ));
    assert!(
        entry
            .categories
            .iter()
            .any(|c| c.purpose.contains("tasks.github"))
    );
}
