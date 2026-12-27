//! Project skillsets, per-thread skills and their delivery (ADR-0094 decisions 6, 7, 8, 11; plan
//! threads-skills T3 and the core side of T4): validation at `/skills/i`, the pinned versions a
//! thread keeps, the manifest-only binding, the internal route and the old-guest check.

use base64::Engine;
use serde_json::{Value, json};
use wrapt_threads::sandbox;
use wrapt_threads::{LoopRunSpec, create_loop_run};
use wrapt_threads_api::internal::{
    CAPABILITY_SKILLS_V1, InternalErrorCode, MachineInfo, SkillQuery, StateReport, Transition,
};
use wrapt_threads_api::{SandboxState, ThreadAgent};

use crate::support::http::{Api, Reply};
use crate::support::*;

const SKILLS: &str = "/api/v1/threads/skills";
const ONE_SKILL: &str = "/api/v1/threads/skills/{id}";
const SKILLSET: &str = "/api/v1/threads/skillsets/{project}";
const OPTIONS: &str = "/api/v1/threads/options";

fn md(name: &str, text: &str) -> String {
    format!("---\nname: {name}\ndescription: {text}\n---\n\n# {name}\n")
}

async fn add_skill(api: &Api, name: &str) -> String {
    let r = api
        .call(
            "tok-admin",
            "POST",
            SKILLS,
            SKILLS,
            &[],
            Some(json!({"name": name, "files": [
                {"path": "SKILL.md", "content": md(name, "First.")},
                {"path": "scripts/run.sh", "content": "echo hi\n", "executable": true}
            ]})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body["id"].as_str().unwrap().to_owned()
}

async fn edit_skill(api: &Api, id: &str, name: &str, text: &str) -> Reply {
    let r = api
        .call(
            "tok-admin",
            "PATCH",
            ONE_SKILL,
            &format!("{SKILLS}/{id}"),
            &[],
            Some(json!({"files": [{"path": "SKILL.md", "content": md(name, text)}]})),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    r
}

async fn delete_skill(api: &Api, id: &str) {
    let r = api
        .call(
            "tok-admin",
            "DELETE",
            ONE_SKILL,
            &format!("{SKILLS}/{id}"),
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 204, "{}", r.body);
}

/// A platform project with one bound repo; returns `(id, slug)`.
async fn make_project(api: &Api, name: &str) -> (String, String) {
    let id = api.fx.pproject(name, &[("acme/app", "main")]).await;
    (id.to_string(), name.to_lowercase())
}

fn skillset(slug: &str) -> (String, String) {
    (
        SKILLSET.to_owned(),
        format!("/api/v1/threads/skillsets/{slug}"),
    )
}

async fn get_skillset(api: &Api, token: &str, slug: &str) -> Reply {
    let (template, uri) = skillset(slug);
    api.call(token, "GET", &template, &uri, &[], None).await
}

async fn patch_skillset_as(
    api: &Api,
    token: &str,
    slug: &str,
    etag: Option<&str>,
    body: Value,
) -> Reply {
    let (template, uri) = skillset(slug);
    let headers: Vec<(&str, &str)> = etag.map(|e| ("if-match", e)).into_iter().collect();
    api.call(token, "PATCH", &template, &uri, &headers, Some(body))
        .await
}

async fn patch_skillset(api: &Api, slug: &str, body: Value) -> Reply {
    patch_skillset_as(api, "tok-admin", slug, None, body).await
}

async fn start(api: &Api, body: Value) -> Reply {
    api.create("tok-ann", &[], body).await
}

fn skill_names(thread: &Value) -> Vec<(String, Value, bool)> {
    thread["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| {
            (
                s["name"].as_str().unwrap().to_owned(),
                s["version"].clone(),
                s["builtin"].as_bool().unwrap(),
            )
        })
        .collect()
}

fn library_only(thread: &Value) -> Vec<(String, i64)> {
    skill_names(thread)
        .into_iter()
        .filter(|s| !s.2)
        .map(|s| (s.0, s.1.as_i64().unwrap()))
        .collect()
}

async fn pointer(r: &Reply) -> String {
    assert_eq!(r.status, 422, "{}", r.body);
    r.body["errors"][0]["pointer"].as_str().unwrap().to_owned()
}

#[tokio::test]
async fn a_project_skillset_round_trips_in_order_and_defaults_to_builtins_on() {
    let api = Api::new().await;
    let alpha = add_skill(&api, "alpha").await;
    let beta = add_skill(&api, "beta").await;
    let (_, web) = make_project(&api, "Web").await;
    // No skillset yet: empty list, built-ins listed, version 1.
    let plain = get_skillset(&api, "tok-ann", &web).await;
    assert_eq!(plain.status, 200, "{}", plain.body);
    assert_eq!(plain.body["skills"], json!([]));
    assert_eq!(plain.body["include_builtins"], true);
    assert_eq!(plain.body["version"], 1);
    assert_eq!(plain.body["project"]["slug"], "web");

    let r = patch_skillset(
        &api,
        &web,
        json!({"skills": [beta, alpha], "include_builtins": false}),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let names: Vec<&str> = r.body["skills"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["beta", "alpha"]);
    assert_eq!(r.body["include_builtins"], false);
    assert_eq!(r.body["version"], 2);
    let got = get_skillset(&api, "tok-ann", &web).await;
    assert_eq!(got.body, r.body);

    // A patch replaces the set; an untouched flag stays; an empty list clears.
    let r = patch_skillset(&api, &web, json!({"skills": [alpha]})).await;
    assert_eq!(r.body["skills"][0]["name"], "alpha");
    assert_eq!(r.body["skills"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["include_builtins"], false);
    let r = patch_skillset(&api, &web, json!({"include_builtins": true})).await;
    assert_eq!(r.body["skills"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["include_builtins"], true);
    let r = patch_skillset(&api, &web, json!({"skills": []})).await;
    assert_eq!(r.body["skills"], json!([]));

    // The start dialog's options carry the set.
    patch_skillset(&api, &web, json!({"skills": [beta]})).await;
    let options = api
        .call("tok-ann", "GET", OPTIONS, OPTIONS, &[], None)
        .await;
    assert_eq!(options.status, 200, "{}", options.body);
    let opt = options.body["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["slug"] == "web")
        .unwrap();
    assert_eq!(opt["skills"], json!(["beta"]));
    assert_eq!(opt["include_builtins"], true);
}

#[tokio::test]
async fn skillset_skills_must_be_live_distinct_and_at_most_twenty() {
    let api = Api::new().await;
    let gone = add_skill(&api, "gone").await;
    let kept = add_skill(&api, "kept").await;
    delete_skill(&api, &gone).await;
    let (_, p) = make_project(&api, "Proj").await;
    let unknown = uuid::Uuid::now_v7().to_string();
    for (skills, at) in [
        (json!([kept, unknown]), "/skills/1"),
        (json!([gone]), "/skills/0"),
        (json!([kept, kept]), "/skills/1"),
    ] {
        let r = patch_skillset(&api, &p, json!({ "skills": skills })).await;
        assert_eq!(pointer(&r).await, at, "{skills}");
    }
    let many: Vec<String> = (0..21).map(|_| uuid::Uuid::now_v7().to_string()).collect();
    let r = patch_skillset(&api, &p, json!({ "skills": many })).await;
    assert_eq!(pointer(&r).await, "/skills");
    // A refused edit changes nothing.
    let ok = patch_skillset(&api, &p, json!({"skills": [kept]})).await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let r = patch_skillset(&api, &p, json!({"skills": [gone]})).await;
    assert_eq!(pointer(&r).await, "/skills/0");
    let again = get_skillset(&api, "tok-ann", &p).await;
    assert_eq!(again.body["skills"][0]["name"], "kept");
    assert_eq!(again.body["version"], 2);
}

#[tokio::test]
async fn a_stale_if_match_is_412_and_only_project_or_workspace_admins_write() {
    use wrapt_projects_api::ProjectRole;
    let api = Api::new().await;
    let kept = add_skill(&api, "kept").await;
    let (id, p) = make_project(&api, "Web").await;
    let id: uuid::Uuid = id.parse().unwrap();
    // A stale version is 412 and names the current one.
    let v1 = get_skillset(&api, "tok-admin", &p)
        .await
        .header("etag")
        .to_owned();
    let first = patch_skillset(&api, &p, json!({"skills": [kept]})).await;
    assert_eq!(first.status, 200, "{}", first.body);
    let etag = first.header("etag").to_owned();
    let stale = patch_skillset_as(&api, "tok-admin", &p, Some(&v1), json!({})).await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current_version"], 2);
    // A plain member (not a project admin) may read but not write.
    let r = patch_skillset_as(&api, "tok-ann", &p, Some(&etag), json!({"skills": []})).await;
    assert_eq!(r.status, 403, "{}", r.body);
    // Once Ann is a project admin she writes; Bob, a plain member of the project, still cannot.
    api.fx.projects.member(id, user(1), ProjectRole::Admin);
    api.fx.projects.member(id, user(2), ProjectRole::Member);
    let ok = patch_skillset_as(&api, "tok-ann", &p, Some(&etag), json!({"skills": []})).await;
    assert_eq!(ok.status, 200, "{}", ok.body);
    let bob = patch_skillset_as(&api, "tok-bob", &p, None, json!({"skills": []})).await;
    assert_eq!(bob.status, 403, "{}", bob.body);
    // An agent never writes, and a guest never reads.
    let agent = patch_skillset_as(&api, "tok-agent", &p, None, json!({})).await;
    assert_eq!(agent.status, 403, "{}", agent.body);
    let guest = get_skillset(&api, "tok-guest", &p).await;
    assert_eq!(guest.status, 403, "{}", guest.body);
    // An unknown project is a 404.
    let r = get_skillset(&api, "tok-ann", "nowhere").await;
    assert_eq!(r.status, 404, "{}", r.body);
}

#[tokio::test]
async fn a_pat_without_the_threads_scopes_cannot_read_or_write_a_skillset() {
    let api = Api::new().await;
    let (_, p) = make_project(&api, "Web").await;
    // An admin's token scoped to another module reads and writes nothing here (ADR-0009).
    let r = get_skillset(&api, "tok-admin-tasks-read", &p).await;
    assert_eq!(r.status, 403, "get tasks:read: {}", r.body);
    let r = patch_skillset_as(&api, "tok-admin-tasks-read", &p, None, json!({})).await;
    assert_eq!(r.status, 403, "patch tasks:read: {}", r.body);
    // threads:read reads but does not write.
    let r = get_skillset(&api, "tok-admin-threads-read", &p).await;
    assert_eq!(r.status, 200, "get threads:read: {}", r.body);
    let r = patch_skillset_as(&api, "tok-admin-threads-read", &p, None, json!({})).await;
    assert_eq!(r.status, 403, "patch threads:read: {}", r.body);
    // threads:write writes.
    let r = patch_skillset_as(&api, "tok-admin-threads-write", &p, None, json!({})).await;
    assert_eq!(r.status, 200, "patch threads:write: {}", r.body);
}

#[tokio::test]
async fn a_skillset_write_is_audited_and_emits_the_event() {
    let api = Api::new().await;
    let alpha = add_skill(&api, "alpha").await;
    let (id, p) = make_project(&api, "Web").await;
    let r = patch_skillset(&api, &p, json!({"skills": [alpha]})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    let rows = api.fx.events("threads.skillset.updated").await;
    assert_eq!(rows.len(), 1);
    let payload: Value = sqlx::Row::try_get(&rows[0], "payload").unwrap();
    assert_eq!(payload["project_id"], id);
    assert_eq!(payload["skills"], json!([alpha]));
    assert_eq!(payload["include_builtins"], true);
    assert_eq!(payload["version"], 2);
    // The project's own thread events and the legacy `threads.project.*` events are not emitted.
    assert!(api.fx.events("threads.project.updated").await.is_empty());
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'threads.skillset.updated'",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(audited, 1);
}

#[tokio::test]
async fn a_thread_takes_the_project_set_an_override_or_an_empty_override() {
    let api = Api::new().await;
    let alpha = add_skill(&api, "alpha").await;
    add_skill(&api, "beta").await;
    let (project, slug) = make_project(&api, "Web").await;
    patch_skillset(&api, &slug, json!({"skills": [alpha]})).await;

    // Absent: the project's set, then the built-ins (the project lists them by default).
    let t = start(&api, json!({"goal": "a", "project": project})).await;
    assert_eq!(t.status, 201, "{}", t.body);
    assert_eq!(library_only(&t.body), [("alpha".to_owned(), 1)]);
    let builtin: Vec<_> = skill_names(&t.body).into_iter().filter(|s| s.2).collect();
    assert!(
        builtin
            .iter()
            .any(|s| s.0 == "wrapt-writes" && s.1.is_null())
    );
    // Library rows come first, built-ins after.
    assert_eq!(skill_names(&t.body)[0].0, "alpha");

    // Present: replaces the set, in the order given.
    let t = start(
        &api,
        json!({"goal": "b", "project": slug, "skills": ["beta", "alpha"]}),
    )
    .await;
    assert_eq!(
        library_only(&t.body),
        [("beta".to_owned(), 1), ("alpha".to_owned(), 1)]
    );

    // Present and empty: no library skills.
    let t = start(&api, json!({"goal": "c", "project": project, "skills": []})).await;
    assert!(library_only(&t.body).is_empty());

    // The built-in flag follows the project, and a request overrides it.
    patch_skillset(&api, &slug, json!({"include_builtins": false})).await;
    let t = start(&api, json!({"goal": "d", "project": project})).await;
    assert!(skill_names(&t.body).iter().all(|s| !s.2), "{}", t.body);
    let t = start(
        &api,
        json!({"goal": "e", "project": project, "include_builtins": true}),
    )
    .await;
    assert!(skill_names(&t.body).iter().any(|s| s.2));

    // Another project's skills are not this one's; skills may still be asked for by name.
    let t = start(&api, json!({"goal": "f", "skills": ["beta"]})).await;
    assert_eq!(t.status, 201, "{}", t.body);
    assert_eq!(library_only(&t.body), [("beta".to_owned(), 1)]);
    assert!(skill_names(&t.body).iter().any(|s| s.2));
    let none = start(&api, json!({"goal": "g"})).await;
    assert!(library_only(&none.body).is_empty());
}

#[tokio::test]
async fn thread_skills_must_be_live_distinct_and_at_most_twenty() {
    let api = Api::new().await;
    let gone = add_skill(&api, "gone").await;
    add_skill(&api, "kept").await;
    delete_skill(&api, &gone).await;
    for (skills, at) in [
        (json!(["kept", "nope"]), "/skills/1"),
        (json!(["gone"]), "/skills/0"),
        (json!(["kept", "kept"]), "/skills/1"),
        (json!(["start-intent"]), "/skills/0"),
    ] {
        let r = start(&api, json!({"goal": "x", "skills": skills})).await;
        assert_eq!(pointer(&r).await, at, "{skills}");
    }
    let many: Vec<String> = (0..21).map(|i| format!("s{i}")).collect();
    let r = start(&api, json!({"goal": "x", "skills": many})).await;
    assert_eq!(pointer(&r).await, "/skills");
    assert_eq!(
        api.fx.thread_count().await,
        0,
        "a refused start leaves no thread"
    );
}

#[tokio::test]
async fn a_thread_keeps_its_pinned_versions_after_an_edit_and_after_a_delete() {
    let api = Api::new().await;
    let id = add_skill(&api, "alpha").await;
    let t = start(&api, json!({"goal": "a", "skills": ["alpha"]})).await;
    assert_eq!(library_only(&t.body), [("alpha".to_owned(), 1)]);
    let key = t.body["key"].as_str().unwrap().to_owned();
    let digest_v1: String = api
        .fx
        .scalar(
            "SELECT digest FROM threads.thread_skill ts JOIN threads.thread t ON t.id = ts.thread_id
             WHERE t.number = $1::bigint",
            &number_of(&key).to_string(),
        )
        .await;

    edit_skill(&api, &id, "alpha", "Second.").await;
    // The existing thread still says v1; a new thread pins v2.
    let again = api.get("tok-ann", &key).await;
    assert_eq!(library_only(&again.body), [("alpha".to_owned(), 1)]);
    let newer = start(&api, json!({"goal": "b", "skills": ["alpha"]})).await;
    assert_eq!(library_only(&newer.body), [("alpha".to_owned(), 2)]);

    delete_skill(&api, &id).await;
    let after = api.get("tok-ann", &key).await;
    assert_eq!(library_only(&after.body), [("alpha".to_owned(), 1)]);
    // The binding still names v1 with the digest recorded at creation.
    let binding = sandbox::binding(&api.fx.deps, "th-1").await.unwrap();
    assert_eq!(binding.library_skills.len(), 1);
    assert_eq!(binding.library_skills[0].version, 1);
    assert_eq!(binding.library_skills[0].digest, digest_v1);
    // And a new thread cannot start with the deleted skill.
    let r = start(&api, json!({"goal": "c", "skills": ["alpha"]})).await;
    assert_eq!(pointer(&r).await, "/skills/0");
}

#[tokio::test]
async fn the_options_list_the_live_library_skills_with_their_latest_version() {
    let api = Api::new().await;
    let a = add_skill(&api, "alpha").await;
    let b = add_skill(&api, "beta").await;
    edit_skill(&api, &a, "alpha", "Second.").await;
    delete_skill(&api, &b).await;
    let o = api
        .call("tok-ann", "GET", OPTIONS, OPTIONS, &[], None)
        .await;
    assert_eq!(o.status, 200, "{}", o.body);
    assert_eq!(
        o.body["skills"],
        json!([{"name": "alpha", "description": "Second.", "latest_version": 2}])
    );
}

#[tokio::test]
async fn the_binding_is_a_manifest_without_content() {
    let api = Api::new().await;
    add_skill(&api, "alpha").await;
    add_skill(&api, "beta").await;
    start(&api, json!({"goal": "a", "skills": ["beta", "alpha"]})).await;
    let binding = sandbox::binding(&api.fx.deps, "th-1").await.unwrap();
    let names: Vec<_> = binding
        .library_skills
        .iter()
        .map(|s| s.name.as_str())
        .collect();
    assert_eq!(names, ["beta", "alpha"]);
    let first = &binding.library_skills[0];
    assert_eq!(first.version, 1);
    assert_eq!(first.digest.len(), 64);
    assert!(first.size > 0);
    // An interactive thread's image-skill list stays empty.
    assert!(binding.skills.is_empty());
    let text = serde_json::to_string(&binding).unwrap();
    assert!(!text.contains("echo hi"), "no content in the binding");
    assert!(!text.contains("content"), "no content field in the binding");
    // A thread without library skills serialises as before.
    start(&api, json!({"goal": "b"})).await;
    let plain = sandbox::binding(&api.fx.deps, "th-2").await.unwrap();
    assert!(plain.library_skills.is_empty());
    assert!(
        serde_json::to_value(&plain)
            .unwrap()
            .get("library_skills")
            .is_none()
    );
}

fn q(generation: u64) -> SkillQuery {
    SkillQuery {
        generation,
        plugin: None,
        plugin_version: None,
    }
}

#[tokio::test]
async fn the_internal_route_serves_only_the_pinned_name_and_version_for_the_current_generation() {
    let api = Api::new().await;
    let id = add_skill(&api, "alpha").await;
    add_skill(&api, "other").await;
    start(&api, json!({"goal": "a", "skills": ["alpha"]})).await;
    start(&api, json!({"goal": "b", "skills": ["other"]})).await;
    let deps = &api.fx.deps;

    let got = sandbox::skill(deps, "th-1", "alpha", 1, &q(1))
        .await
        .unwrap();
    assert_eq!((got.name.as_str(), got.version), ("alpha", 1));
    assert_eq!(got.digest.len(), 64);
    let paths: Vec<_> = got.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(paths, ["SKILL.md", "scripts/run.sh"]);
    let script = &got.files[1];
    assert!(script.executable);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(&script.content_b64)
        .unwrap();
    assert_eq!(bytes, b"echo hi\n");
    assert!(!got.files[0].executable);

    // Stale generation: 409 stale_generation.
    for stale in [0, 2] {
        let e = sandbox::skill(deps, "th-1", "alpha", 1, &q(stale))
            .await
            .unwrap_err();
        assert_eq!(e.code, InternalErrorCode::StaleGeneration);
    }
    // Not in this thread's record: another skill, another version, another thread's skill,
    // an unknown sandbox.
    for (sb, name, version) in [
        ("th-1", "other", 1),
        ("th-1", "alpha", 2),
        ("th-1", "nope", 1),
        ("th-2", "alpha", 1),
        ("th-9", "alpha", 1),
    ] {
        let e = sandbox::skill(deps, sb, name, version, &q(1))
            .await
            .unwrap_err();
        assert_eq!(e.code, InternalErrorCode::NotFound, "{sb} {name} {version}");
    }
    // A bad name or version in the path is a not-found, never a path walk.
    let e = sandbox::skill(deps, "th-1", "../etc", 1, &q(1))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::NotFound);

    // The pinned version is served after an edit and after a delete.
    edit_skill(&api, &id, "alpha", "Second.").await;
    let e = sandbox::skill(deps, "th-1", "alpha", 2, &q(1))
        .await
        .unwrap_err();
    assert_eq!(e.code, InternalErrorCode::NotFound, "v2 was never pinned");
    delete_skill(&api, &id).await;
    let again = sandbox::skill(deps, "th-1", "alpha", 1, &q(1))
        .await
        .unwrap();
    assert_eq!(again.digest, got.digest);
    assert_eq!(again.files, got.files);
}

fn loop_spec(skills: &[&str]) -> LoopRunSpec {
    LoopRunSpec {
        project: None,
        run_ref: "L-6/run-42".to_owned(),
        loop_key: "L-6".to_owned(),
        version: 3,
        mode: "normal".to_owned(),
        trigger_kind: "schedule".to_owned(),
        trigger_key: "schedule:2026-10-26T06:00:00Z".to_owned(),
        owner: user(1),
        agent: ThreadAgent::Claude,
        model: None,
        machine: json!({"size": "8x32", "repos": [{"repo": "acme/app", "base_branch": "main"}]}),
        skills: skills.iter().map(|s| (*s).to_owned()).collect(),
        scopes: vec!["tasks:read".to_owned()],
        toolsets: vec!["core".to_owned()],
        data_classes: Vec::new(),
        integrations: Vec::new(),
        tools: vec!["toolset:core".to_owned()],
        policies: json!({}),
        instructions: "Triage.".to_owned(),
        inputs: json!({}),
        last_successful_run_at: None,
        deadline_at: "2026-10-26T12:00:00Z".parse().unwrap(),
    }
}

#[tokio::test]
async fn a_loop_run_pins_library_names_and_keeps_image_names_in_skills() {
    let api = Api::new().await;
    add_skill(&api, "weekly-digest").await;
    let cx = api.fx.system_cx();
    let created = create_loop_run(
        &api.fx.deps,
        &cx,
        loop_spec(&["triage", "weekly-digest", "wrapt-writes"]),
    )
    .await
    .unwrap();
    let sandbox_id = format!("th-{}", number_of(&created.thread));
    let binding = sandbox::binding(&api.fx.deps, &sandbox_id).await.unwrap();
    // The library name is pinned and delivered by manifest; the others stay image names.
    assert_eq!(binding.skills, ["triage", "wrapt-writes"]);
    assert_eq!(binding.library_skills.len(), 1);
    assert_eq!(binding.library_skills[0].name, "weekly-digest");
    assert_eq!(binding.library_skills[0].version, 1);
    let got = sandbox::skill(&api.fx.deps, &sandbox_id, "weekly-digest", 1, &q(1))
        .await
        .unwrap();
    assert_eq!(got.name, "weekly-digest");
    // The thread detail lists it with its version.
    let detail = api.get("tok-ann", &created.thread).await;
    assert_eq!(
        library_only(&detail.body),
        [("weekly-digest".to_owned(), 1)]
    );
}

async fn ready(api: &Api, sandbox_id: &str, capabilities: &[&str]) {
    let mut r = StateReport {
        epoch: None,
        runner_user: None,
        generation: 1,
        transition: Transition::Attach,
        attempt: 1,
        state: SandboxState::Ready,
        machine: None,
        workspace_ref: None,
        snapshot_ref: None,
        dirty: None,
        error: None,
        unsupported: None,
    };
    r.machine = Some(MachineInfo {
        id: "m-fictional-1".to_owned(),
        address: Some("10.20.0.7".parse().unwrap()),
        image: Some("registry.example/wrapt-thread:stable".to_owned()),
        limits: None,
        zone: None,
        started_at: None,
        wrapt: None,
        capabilities: capabilities.iter().map(|c| (*c).to_owned()).collect(),
    });
    sandbox::report_state(&api.fx.deps, sandbox_id, &r)
        .await
        .unwrap();
}

async fn failure(api: &Api, key: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT status, failure_detail FROM threads.thread WHERE number = $1")
        .bind(number_of(key))
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap()
}

const OLD_IMAGE: &str =
    "this machine image cannot receive library skills; rebuild the thread image";

#[tokio::test]
async fn an_old_guest_without_skills_v1_fails_the_start_with_a_clear_step_failure() {
    let api = Api::new().await;
    add_skill(&api, "alpha").await;
    start(&api, json!({"goal": "a", "skills": ["alpha"]})).await;
    ready(&api, "th-1", &[]).await;
    let (status, detail) = failure(&api, "TH-1").await;
    assert_eq!(status, "failed");
    assert_eq!(detail.as_deref(), Some(OLD_IMAGE));
    let step: (String, Option<String>) = sqlx::query_as(
        "SELECT state, detail FROM threads.provision_step WHERE key = 'start_agent'",
    )
    .fetch_one(api.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(step.0, "failed");
    assert_eq!(step.1.as_deref(), Some(OLD_IMAGE));
    // The failed card shows the reason (the steps of the next generation start over).
    let view = api.get("tok-ann", "TH-1").await;
    assert_eq!(view.body["failure"]["detail"], OLD_IMAGE, "{}", view.body);
    assert_eq!(view.body["failure"]["class"], "driver_failed");
}

#[tokio::test]
async fn a_guest_that_announces_skills_v1_and_a_thread_without_skills_start_normally() {
    let api = Api::new().await;
    add_skill(&api, "alpha").await;
    start(&api, json!({"goal": "a", "skills": ["alpha"]})).await;
    start(&api, json!({"goal": "b"})).await;
    ready(&api, "th-1", &[CAPABILITY_SKILLS_V1]).await;
    assert_eq!(failure(&api, "TH-1").await.0, "provisioning");
    // No library skills: an old guest is fine, whatever it announces.
    ready(&api, "th-2", &[]).await;
    assert_eq!(failure(&api, "TH-2").await.0, "provisioning");
}

#[tokio::test]
async fn a_guest_gets_no_library_skills_and_cannot_pick_them() {
    let api = Api::new().await;
    add_skill(&api, "kept").await;
    let r = api
        .create("tok-guest", &[], json!({"goal": "x", "skills": ["kept"]}))
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(api.fx.thread_count().await, 0);
    let ok = api.create("tok-guest", &[], json!({"goal": "x"})).await;
    assert_eq!(ok.status, 201, "{}", ok.body);
    assert!(library_only(&ok.body).is_empty());
    let empty = api
        .create("tok-guest", &[], json!({"goal": "y", "skills": []}))
        .await;
    assert_eq!(empty.status, 201, "{}", empty.body);
    assert!(library_only(&empty.body).is_empty());
}
