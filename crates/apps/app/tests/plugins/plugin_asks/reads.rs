//! What a program learns: each path once as it should be, and once as somebody who may not know.

use serde_json::{Value, json};
use wrapt_core::principal::{Principal, Role};

use super::world::{ALL, Program, Who, World};
use crate::support::integrations::{Api, Github, borrowed, master_key};
use crate::support::{MAYA, TOM};

/// Every path, with the permission it needs, whether it changes something, and a question.
const PATHS: &[(&str, &str)] = &[
    ("people/person", "people:read"),
    ("people/by_handle", "people:read"),
    ("people/names", "people:read"),
    ("people/rights", "people:read"),
    ("time-zones/time_zone", "people:read"),
    ("projects/find", "projects:read"),
    ("projects/find_many", "projects:read"),
    ("projects/memberships", "projects:read"),
    ("projects/is_project_admin", "projects:read"),
    ("files/list_for_owner", "files:read"),
    ("github/pull_request", "github:read"),
    ("github/users_by_login", "github:read"),
    ("github/logins_of", "github:read"),
    ("github/check_suites", "github:read"),
    ("saved-views/read", "views:read"),
    ("records/resolve", "links:read"),
    ("record-files/erase", "files:write"),
    ("record-files/retire", "files:write"),
    ("record-files/is_image_of", "files:write"),
    ("comments/counts", "comments:read"),
    ("search/query", "search:read"),
    ("proposals/submit", "review:write"),
    ("proposals/gate", "review:write"),
    ("proposals/get", "review:read"),
    ("inbox/on_event", "inbox:write"),
    ("inbox/raise", "inbox:write"),
    ("inbox/resolve", "inbox:write"),
];

#[tokio::test]
async fn each_path_needs_its_own_permission() {
    let api = Api::new(&[]).await;
    let nothing = Program::new(&api, &["tasks:write"], &[]);
    for (path, needs) in PATHS {
        let refused = nothing.refused(Who::Itself, path, json!({})).await;
        assert_eq!(refused, (403, "forbidden".to_owned()), "{path}");
        // With it the question is read, and has no arguments.
        let allowed = Program::new(&api, &[*needs], &[]);
        let refused = allowed.refused(Who::Itself, path, json!({})).await;
        assert_eq!(refused.0, 400, "{path}: {refused:?}");
    }
    // Writing proposals includes reading them, and not the other way round.
    let writes = Program::new(&api, &["review:write"], &[]);
    let question = json!({"key": "PC-999"});
    let (status, _) = writes.ask(Who::Itself, "proposals/get", question).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn what_is_not_offered_cannot_be_asked() {
    let api = Api::new(&[]).await;
    let all = Program::new(&api, ALL, &[]);
    for path in [
        "people/principals_for",
        "people/rights_changed",
        "files/download_url",
        "files/delete",
        "files/set_legal_hold",
        "proposals/approve",
        "projects/create",
        "settings/read",
        "directory/people",
        "actor/seal",
        "describe",
    ] {
        let (status, code) = all.refused(Who::Itself, path, json!({})).await;
        assert_eq!(status, 404, "{path}: {code}");
    }
}

#[tokio::test]
async fn people_are_known_to_everybody_but_guests() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &["crm.pii"]);
    let tom = w.cx(TOM).await;
    let maya = json!({"id": MAYA});
    let person = program.ok(Who::Asking(&tom), "people/person", maya.clone());
    assert_eq!(person.await["display_name"], "Maya Lind");
    let by_handle = json!({"handles": ["maya", "nobody"]});
    let found = program.ok(Who::Itself, "people/by_handle", by_handle.clone());
    assert_eq!(found.await, json!({"maya": MAYA}));
    let names = json!({"ids": [MAYA, TOM]});
    let found = program.ok(Who::Asking(&tom), "people/names", names.clone());
    assert_eq!(found.await.as_object().unwrap().len(), 2);

    let guest = |p: Principal| Principal::new(p.user_id, Role::Guest, p.kind);
    let guest = w.cx_with(TOM, guest).await;
    for who in [Who::Asking(&guest), Who::Named(&guest)] {
        let person = program.ok(who, "people/person", maya.clone()).await;
        assert!(person.is_null(), "{person}");
    }
    let found = program.ok(Who::Asking(&guest), "people/by_handle", by_handle);
    assert_eq!(found.await, json!({}));
    let found = program.ok(Who::Asking(&guest), "people/names", names).await;
    assert!(found.get(MAYA.to_string()).is_none(), "{found}");

    let zone = program.ok(Who::Itself, "time-zones/time_zone", json!({"user": TOM}));
    assert_eq!(zone.await, "UTC");
}

/// The plugin decides with these rights who hears of a change. They are never more than the
/// administrator accepted for the plugin.
#[tokio::test]
async fn the_rights_of_people_end_where_those_of_the_plugin_do() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &["crm.pii"]);
    for user in [MAYA, TOM] {
        w.grant(user, "crm.pii").await;
        w.grant(user, "revenue").await;
    }
    let question = json!({"ids": [MAYA, TOM, uuid::Uuid::now_v7()]});
    let (status, rights) = program.ask(Who::Itself, "people/rights", question).await;
    assert_eq!(status, 200, "{rights}");
    assert_eq!(rights.as_object().unwrap().len(), 2, "{rights}");
    for (user, projects) in [(MAYA, vec![w.here, w.there]), (TOM, vec![w.here])] {
        let rights = rights[user.to_string()].clone();
        let principal = wrapt_plugin_link::Rights::read(rights).unwrap();
        for project in &projects {
            assert!(principal.projects.contains(*project), "{user}");
        }
        assert!(!principal.projects.contains(w.without), "Tasks is off");
        if user == TOM {
            assert!(!principal.projects.contains(w.there));
        }
        let scopes = principal.scopes.clone().unwrap();
        let has = |name: &str| scopes.iter().any(|s| *s == name.parse().unwrap());
        assert!(has("tasks:write") && has("dc:crm.pii"), "{scopes:?}");
        assert!(!has("dc:revenue") && !has("notes:read"), "{scopes:?}");
        assert!(!scopes.grants_module_named("notes", wrapt_core::principal::ScopeLevel::Read));
        assert_eq!(principal.plugin_id.as_deref(), Some("tasks"));
    }
    let many: Vec<_> = (0..501).map(|_| uuid::Uuid::now_v7()).collect();
    let refused = program.refused(Who::Itself, "people/rights", json!({"ids": many}));
    assert_eq!(refused.await.0, 413);
}

#[tokio::test]
async fn projects_exist_for_those_who_are_in_them() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let find = |key: &str| json!({"key": key});
    let slug = |found: &Value| found["project"]["slug"].clone();

    let found = program.ok(Who::Asking(&maya), "projects/find", find("there"));
    assert_eq!(slug(&found.await), "there");
    for who in [Who::Asking(&tom), Who::Named(&tom)] {
        let found = program.ok(who, "projects/find", find("there")).await;
        assert!(found.is_null(), "{found}");
    }
    // Whoever asks hears that the plugin is off there; for its other work it does not exist.
    let found = program.ok(Who::Asking(&tom), "projects/find", find("without"));
    assert_eq!(slug(&found.await), "without");
    for who in [Who::Named(&tom), Who::Named(&maya), Who::Itself] {
        let found = program.ok(who, "projects/find", find("without")).await;
        assert!(found.is_null(), "{found}");
    }

    let all = json!({"ids": [w.here, w.there, w.without]});
    let found = program.ok(Who::Asking(&tom), "projects/find_many", all.clone());
    let slugs: Vec<Value> = found.await.as_array().unwrap().iter().map(slug).collect();
    assert!(
        slugs.len() == 2 && !slugs.contains(&json!("there")),
        "{slugs:?}"
    );
    let found = program.ok(Who::Itself, "projects/find_many", all).await;
    let found: Vec<Value> = found.as_array().unwrap().iter().map(slug).collect();
    assert!(!found.contains(&json!("without")), "{found:?}");

    // Of the projects of others, only the shared ones.
    let of = json!({"user": MAYA});
    let found = program.ok(Who::Asking(&tom), "projects/memberships", of.clone());
    let found = found.await["projects"].to_string();
    assert!(found.contains(&w.here.to_string()), "{found}");
    assert!(!found.contains(&w.there.to_string()), "{found}");
    assert!(!found.contains(&w.without.to_string()), "{found}");
    let found = program.ok(Who::Itself, "projects/memberships", of).await;
    assert!(found["projects"].to_string().contains(&w.there.to_string()));

    let admin = json!({"user": MAYA, "project": w.there});
    let path = "projects/is_project_admin";
    let yes = program.ok(Who::Asking(&maya), path, admin.clone()).await;
    let no = program.ok(Who::Asking(&tom), path, admin).await;
    assert_eq!((yes, no), (json!(true), json!(false)));
}

#[tokio::test]
async fn files_belong_to_records_that_can_be_read() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (here, there) = (w.task("Here", "here").await, w.task("There", "there").await);
    let note = w.note("Plans", "here").await;
    w.file("tasks", "task", (&here.0, here.1), "here.pdf").await;
    w.file("tasks", "task", (&there.0, there.1), "there.pdf")
        .await;
    w.file("notes", "note", (&note.0, note.1), "note.pdf").await;
    let list = "files/list_for_owner";
    let of = |key: &str| json!({"owner_ref": key});

    for who in [Who::Asking(&tom), Who::Named(&tom), Who::Itself] {
        let found = program.ok(who, list, of(&here.0)).await;
        assert_eq!(found[0]["filename"], "here.pdf", "{found}");
    }
    let found = program.ok(Who::Named(&maya), list, of(&there.0)).await;
    assert_eq!(found[0]["filename"], "there.pdf", "{found}");
    for (who, key) in [
        (Who::Asking(&tom), &there.0),
        // The plugin has no permission for Notes, whoever asks.
        (Who::Asking(&maya), &note.0),
        (Who::Named(&maya), &note.0),
        (Who::Itself, &note.0),
    ] {
        let error = program.error(who, list, of(key)).await;
        assert!(!error.contains(".pdf"), "{error}");
    }
}

#[tokio::test]
async fn comments_are_counted_as_the_caller_reads_them() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (here, there) = (w.task("Here", "here").await, w.task("There", "there").await);
    let note = w.note("Plans", "here").await;
    for (of, item) in [
        (&here.0, "a"),
        (&here.0, "a"),
        (&here.0, "b"),
        (&there.0, "a"),
    ] {
        let comment = json!({"subject": of, "body_md": "Look here.", "anchor": {"item": item}});
        w.rest(&w.api.maya, "POST", "/api/v1/comments", comment)
            .await;
    }
    let path = "comments/counts";
    let of = |key: &str| json!({"subject": key, "items": ["a", "c"]});
    for who in [Who::Asking(&tom), Who::Named(&tom)] {
        assert_eq!(program.ok(who, path, of(&here.0)).await, json!({"a": 2}));
    }
    let found = program.ok(Who::Asking(&maya), path, of(&there.0)).await;
    assert_eq!(found, json!({"a": 1}));
    for (who, key) in [(Who::Asking(&tom), &there.0), (Who::Named(&maya), &note.0)] {
        program.error(who, path, of(key)).await;
    }
}

#[tokio::test]
async fn the_search_finds_records_of_the_plugin_that_the_caller_sees() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (here, there) = (
        w.task("Porcelain here", "here").await,
        w.task("Porcelain there", "there").await,
    );
    let platform = &w.api.t.app.platform;
    let cx = wrapt_core::Ctx::system("test", w.api.t.clock.clone());
    let indexer = platform.search_providers.indexer(&platform.db);
    let tasks = platform.search_providers.by_prefix("T").unwrap();
    let all = [here.1, there.1];
    let indexed = indexer.index_entities(&cx, tasks.as_ref(), &all);
    indexed.await.unwrap();

    let path = "search/query";
    let of = |kinds: Value| json!({"req": {"q": "porcelain", "kinds": kinds}});
    let found = async |who: Who<'_>| -> Vec<String> {
        let found = program.ok(who, path, of(json!(["task"]))).await;
        let groups = found["groups"].as_array().unwrap().iter();
        let items = groups.flat_map(|g| g["items"].as_array().unwrap());
        let mut found: Vec<_> = items
            .map(|i| i["ref"].as_str().unwrap().to_owned())
            .collect();
        found.sort();
        found
    };
    assert_eq!(
        found(Who::Asking(&maya)).await,
        [here.0.clone(), there.0.clone()]
    );
    for who in [Who::Asking(&tom), Who::Named(&tom)] {
        assert_eq!(found(who).await, std::slice::from_ref(&here.0));
    }
    for kinds in [
        json!(null),
        json!([]),
        json!(["note"]),
        json!(["task", "note"]),
    ] {
        let error = program.error(Who::Asking(&maya), path, of(kinds.clone()));
        assert!(error.await.contains("its own kinds"), "{kinds}");
    }
}

#[tokio::test]
async fn views_are_those_of_the_plugins_own_lists() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let query = json!({"filter": {"and": []}, "sort": []});
    for (collection, name) in [("tasks", "Mine"), ("crm_people", "Mine too")] {
        let view = json!({"collection": collection, "name": name, "query": query, "layout": {}});
        w.rest(&w.api.maya, "POST", "/api/v1/views", view).await;
    }
    let read = |collection: &str, name: &str| json!({"collection": collection, "selector": name});
    let path = "saved-views/read";
    let found = program.ok(Who::Asking(&maya), path, read("tasks", "Mine"));
    assert!(found.await["query"].is_object());
    for who in [Who::Asking(&tom), Who::Itself] {
        let found = program.ok(who, path, read("tasks", "Mine")).await;
        assert!(found.is_null(), "{found}");
    }
    for foreign in ["crm_people", "tasksx", ""] {
        let question = read(foreign, "Mine too");
        let error = program.error(Who::Asking(&maya), path, question).await;
        assert!(error.contains("does not belong to this plugin"), "{error}");
    }
}

#[tokio::test]
async fn titles_are_those_that_the_caller_sees() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    let (here, there) = (w.task("Here", "here").await, w.task("There", "there").await);
    let (open, closed) = (
        w.note("Open plans", "here").await,
        w.note("Closed plans", "there").await,
    );
    let refs = json!({"refs": [here.0, there.0, open.0, closed.0]});
    let titles = async |who: Who<'_>| -> Vec<Value> {
        let found = program.ok(who, "records/resolve", refs.clone()).await;
        let found = found.as_array().unwrap().iter();
        found.map(|r| r["title"].clone()).collect()
    };
    let no = Value::Null;
    // Whoever asks sees what they see everywhere, also names from Notes.
    assert_eq!(
        titles(Who::Asking(&maya)).await,
        ["Here", "There", "Open plans", "Closed plans"].map(Value::from)
    );
    assert_eq!(
        titles(Who::Asking(&tom)).await,
        [json!("Here"), no.clone(), json!("Open plans"), no.clone()]
    );
    // Without a request the plugin gets only what it has a permission for.
    for who in [Who::Named(&maya), Who::Itself] {
        assert_eq!(
            titles(who).await,
            [json!("Here"), json!("There"), no.clone(), no.clone()]
        );
    }
    assert_eq!(
        titles(Who::Named(&tom)).await,
        [json!("Here"), no.clone(), no.clone(), no]
    );
    let found = program
        .ok(Who::Asking(&tom), "records/resolve", refs)
        .await
        .to_string();
    assert!(!found.contains(&w.there.to_string()), "{found}");
}

#[tokio::test]
async fn a_hidden_record_is_the_same_answer_as_none() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let tom = w.cx(TOM).await;
    let (there, closed) = (
        w.task("There", "there").await.0,
        w.note("Plans", "here").await.0,
    );
    // A contact that everybody may know of and only some may read.
    sqlx::query(
        "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, \
           data_class, project_id) \
         VALUES ($1, 'T', 901, 'tasks', 'task', 'For some', 'org', 'crm.pii', $2)",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(w.here)
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    let refs = [there.as_str(), closed.as_str(), "T-999", "N-999", "T-901"];
    let ask = async |who: Who<'_>| -> Vec<Value> {
        let found = program.ok(who, "records/resolve", json!({"refs": refs}));
        let mut found = found.await.as_array().unwrap().clone();
        for (record, asked) in found.iter_mut().zip(refs) {
            assert_eq!(record["reference"], asked);
            record.as_object_mut().unwrap().remove("reference");
        }
        found
    };
    // Tom is not in the project, and the plugin has no permission for notes.
    let found = ask(Who::Named(&tom)).await;
    assert_eq!(found[2]["state"], "unavailable");
    for hidden in [0, 1, 3] {
        assert_eq!(found[hidden], found[2], "{}", refs[hidden]);
    }
    for who in [Who::Named(&tom), Who::Asking(&tom), Who::Itself] {
        let known = ask(who).await.pop().unwrap();
        assert_eq!(known["state"], "restricted");
        assert!(known["title"].is_null() && known["id"].is_null(), "{known}");
    }

    let many =
        |count: u32| json!({"refs": (1..=count).map(|n| format!("T-{n}")).collect::<Vec<_>>()});
    let found = program.ok(Who::Itself, "records/resolve", many(500)).await;
    assert_eq!(found.as_array().unwrap().len(), 500);
    let refused = program.error(Who::Itself, "records/resolve", many(501));
    assert!(refused.await.contains("too_many"));
}

/// The connection that the configuration names.
pub(super) async fn connect(api: &Api) {
    let cx = wrapt_core::Ctx::system("test", api.t.clock.clone());
    let integrations = &api.t.app.platform.integrations;
    let report = integrations.ensure_configured(&cx).await.unwrap();
    assert_eq!(report.connected, ["github"], "{report:?}");
}

#[tokio::test]
async fn github_is_read_as_it_is_connected() {
    let github = Github::start().await;
    let settings = github.settings(&master_key());
    let api = Api::new(&borrowed(&settings)).await;
    connect(&api).await;
    let program = Program::new(&api, &["github:read"], &[]);
    let question = |repository: &str| json!({"repository": repository, "number": 7});
    let path = "github/pull_request";
    let found = program.ok(Who::Itself, path, question("acme-example/api"));
    assert_eq!(found.await["number"], 7);
    let found = program.ok(Who::Itself, path, question("acme-example/other"));
    assert!(found.await.is_null());
    let of = json!({"logins": ["maya-example"]});
    let found = program.ok(Who::Itself, "github/users_by_login", of).await;
    assert_eq!(found, json!({}));
    let of = json!({"users": [MAYA]});
    let found = program.ok(Who::Itself, "github/logins_of", of).await;
    assert_eq!(found, json!([]));
    let of = json!({"repository": "acme-example/other", "head_sha": "a".repeat(40)});
    let found = program.ok(Who::Itself, "github/check_suites", of).await;
    assert!(found.is_null());
}

/// The Directory is part of this build, so Wrapt answers itself.
#[tokio::test]
async fn merged_contacts_are_named_only_in_projects_that_are_reached() {
    let w = World::new().await;
    let program = Program::new(&w.api, ALL, &[]);
    let (maya, tom) = (w.cx(MAYA).await, w.cx(TOM).await);
    for (n, project) in [(1_i64, w.here), (3, w.there)] {
        let people = [uuid::Uuid::now_v7(), uuid::Uuid::now_v7()];
        for (number, id) in (n..).zip(people) {
            sqlx::query(
                "INSERT INTO directory.person (id, number, project_id, created_by, updated_by, \
                   created_via, updated_via, display_name) \
                 VALUES ($1, $2, $3, $4, $4, '{}', '{}', 'Ada')",
            )
            .bind(id)
            .bind(number)
            .bind(project)
            .bind(MAYA.as_uuid())
            .execute(w.api.t.test.admin())
            .await
            .unwrap();
        }
        sqlx::query(
            "INSERT INTO directory.merge_record (id, project_id, entity, from_id, into_id, \
               snapshot, moved, choices, actor, at, undone_at) \
             VALUES ($1, $2, 'person', $3, $4, '{\"name\": \"Ada\"}', '{}', '{}', $5, now(), \
               now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(project)
        .bind(people[0])
        .bind(people[1])
        .bind(MAYA.as_uuid())
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    }
    let since = json!({"after": null, "limit": 10});
    for method in ["merges_since", "unmerges_since"] {
        let path = format!("contract/directory/{method}");
        let projects = async |who: Who<'_>| {
            let found = program.ok(who, &path, since.clone()).await;
            assert!(!found.to_string().contains("Ada"), "{found}");
            let found = found.as_array().unwrap();
            assert_eq!(found.len(), 2, "whoever reads on finds the next: {found:?}");
            let nil = json!(uuid::Uuid::nil());
            // Without its project a merge does not say who it was about either.
            for m in found {
                let (hidden, text) = (m["project_id"] == nil, m.to_string());
                assert_eq!(m["from_id"] == nil && m["into_id"] == nil, hidden, "{text}");
                assert_ne!(text.contains("P-"), hidden, "{text}");
            }
            let mut found: Vec<_> = found.iter().map(|m| m["project_id"].clone()).collect();
            found.retain(|p| *p != nil);
            found
        };
        assert_eq!(projects(Who::Asking(&maya)).await.len(), 2, "{method}");
        assert_eq!(
            projects(Who::Asking(&tom)).await,
            [json!(w.here)],
            "{method}"
        );
        assert_eq!(projects(Who::Itself).await.len(), 2, "{method}");
    }

    for method in ["people", "organizations", "find_by_identifier", "nothing"] {
        let path = format!("contract/directory/{method}");
        let refused = program.refused(Who::Asking(&maya), &path, json!({})).await;
        assert_eq!(refused, (404, "not_found".to_owned()), "{method}");
    }
    // Not in the manifest, and in the manifest without anybody who answers.
    let refused = program.refused(Who::Itself, "contract/crm/people", json!({}));
    assert_eq!(refused.await, (403, "forbidden".to_owned()));
    let refused = program.refused(Who::Itself, "contract/boards/list", json!({}));
    assert_eq!(refused.await, (503, "plugin_unavailable".to_owned()));
}
