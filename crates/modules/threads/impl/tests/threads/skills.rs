//! The skills library (ADR-0094, plan threads-skills T2): REST shapes validated against the
//! generated OpenAPI document, versions, ETags, restore, soft delete, built-ins, who may read
//! and write, import through the cookie-authenticated stack, events and audit rows.

use std::io::Write;

use base64::Engine;
use serde_json::{Value, json};
use sqlx::Row;

use crate::support::http::{Api, Reply};

const SKILLS: &str = "/api/v1/threads/skills";
const ONE: &str = "/api/v1/threads/skills/{id}";
const IMPORT: &str = "/api/v1/threads/skills:import";

fn md(name: &str, description: &str) -> String {
    format!("---\nname: {name}\ndescription: {description}\n---\n\n# {name}\n")
}

fn files(name: &str, description: &str) -> Value {
    json!([{"path": "SKILL.md", "content": md(name, description)}])
}

async fn create(api: &Api, token: &str, body: Value) -> Reply {
    api.call(token, "POST", SKILLS, SKILLS, &[], Some(body))
        .await
}

async fn create_ok(api: &Api, name: &str) -> Value {
    let r = create(
        api,
        "tok-admin",
        json!({"name": name, "files": files(name, "Does a thing."), "change_note": "first"}),
    )
    .await;
    assert_eq!(r.status, 201, "{}", r.body);
    r.body
}

async fn list(api: &Api, token: &str, query: &str) -> Reply {
    let uri = if query.is_empty() {
        SKILLS.to_owned()
    } else {
        format!("{SKILLS}?{query}")
    };
    api.call(token, "GET", SKILLS, &uri, &[], None).await
}

async fn get(api: &Api, token: &str, id: &str) -> Reply {
    api.call(token, "GET", ONE, &format!("{SKILLS}/{id}"), &[], None)
        .await
}

async fn patch_as(api: &Api, token: &str, id: &str, etag: Option<&str>, body: Value) -> Reply {
    let headers: Vec<(&str, &str)> = etag.map(|e| ("if-match", e)).into_iter().collect();
    api.call(
        token,
        "PATCH",
        ONE,
        &format!("{SKILLS}/{id}"),
        &headers,
        Some(body),
    )
    .await
}

async fn patch(api: &Api, id: &str, etag: Option<&str>, body: Value) -> Reply {
    patch_as(api, "tok-admin", id, etag, body).await
}

async fn delete(api: &Api, token: &str, id: &str) -> Reply {
    api.call(token, "DELETE", ONE, &format!("{SKILLS}/{id}"), &[], None)
        .await
}

async fn versions(api: &Api, token: &str, id: &str) -> Reply {
    let t = "/api/v1/threads/skills/{id}/versions";
    api.call(
        token,
        "GET",
        t,
        &format!("{SKILLS}/{id}/versions"),
        &[],
        None,
    )
    .await
}

async fn version(api: &Api, token: &str, id: &str, n: i32) -> Reply {
    let t = "/api/v1/threads/skills/{id}/versions/{version}";
    api.call(
        token,
        "GET",
        t,
        &format!("{SKILLS}/{id}/versions/{n}"),
        &[],
        None,
    )
    .await
}

async fn restore(api: &Api, token: &str, id: &str, n: i32, etag: Option<&str>) -> Reply {
    let t = "/api/v1/threads/skills/{id}/versions/{version}:restore";
    let headers: Vec<(&str, &str)> = etag.map(|e| ("if-match", e)).into_iter().collect();
    api.call(
        token,
        "POST",
        t,
        &format!("{SKILLS}/{id}/versions/{n}:restore"),
        &headers,
        None,
    )
    .await
}

fn names(r: &Reply) -> Vec<String> {
    r.body
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect()
}

fn library(r: &Reply) -> Vec<String> {
    r.body
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["source"] == "library")
        .map(|p| p["name"].as_str().unwrap().to_owned())
        .collect()
}

fn zip_b64(entries: &[(&str, &[u8])]) -> String {
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut out);
        for (name, data) in entries {
            let opts = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            w.start_file(*name, opts).unwrap();
            w.write_all(data).unwrap();
        }
        w.finish().unwrap();
    }
    base64::engine::general_purpose::STANDARD.encode(out.into_inner())
}

#[tokio::test]
async fn an_administrator_creates_a_skill_and_members_read_it() {
    let api = Api::new().await;
    let made = create_ok(&api, "release-notes").await;
    let id = made["id"].as_str().unwrap().to_owned();
    assert_eq!(made["name"], "release-notes");
    assert_eq!(made["description"], "Does a thing.");
    assert_eq!(made["version"], 1);
    assert_eq!(made["content_version"], 1);
    assert_eq!(made["latest_version"], 1);
    assert_eq!(made["change_note"], "first");
    assert_eq!(made["digest"].as_str().unwrap().len(), 64);
    assert_eq!(made["files"][0]["path"], "SKILL.md");
    assert_eq!(made["files"][0]["executable"], false);
    assert!(made["updated_by"].is_string());
    assert_eq!(made["deleted_at"], Value::Null);

    let r = create(
        &api,
        "tok-admin",
        json!({"name": "other", "files": files("other", "x")}),
    )
    .await;
    assert_eq!(r.status, 201);
    assert_eq!(
        r.header("location"),
        format!("{SKILLS}/{}", r.body["id"].as_str().unwrap())
    );
    assert_eq!(r.header("etag"), "\"1\"");

    let seen = get(&api, "tok-ann", &id).await;
    assert_eq!(seen.status, 200, "{}", seen.body);
    assert_eq!(seen.body["files"], made["files"]);
    assert_eq!(seen.header("etag"), "\"1\"");
    assert_eq!(
        library(&list(&api, "tok-ann", "").await),
        ["other", "release-notes"]
    );
}

#[tokio::test]
async fn the_list_has_the_built_ins_read_only_and_reserves_their_names() {
    let api = Api::new().await;
    create_ok(&api, "my-skill").await;
    let r = list(&api, "tok-ann", "").await;
    assert_eq!(r.status, 200, "{}", r.body);
    let all = names(&r);
    for built_in in ["wrapt-context", "wrapt-writes", "campaigns-plan"] {
        assert!(all.iter().any(|n| n == built_in), "{built_in}");
    }
    let ctx = r
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "wrapt-context")
        .unwrap();
    assert_eq!(ctx["source"], "built_in");
    assert_eq!(ctx["origin"], "harness");
    assert_eq!(ctx["id"], Value::Null);
    assert_eq!(ctx["latest_version"], Value::Null);
    // Sorted by name.
    let mut sorted = all.clone();
    sorted.sort_by_key(|n| n.to_lowercase());
    assert_eq!(all, sorted);
    // A library skill may not take a built-in name, in any case.
    for name in ["wrapt-context", "Campaigns-Plan"] {
        let r = create(
            &api,
            "tok-admin",
            json!({"name": name, "files": files(name, "x")}),
        )
        .await;
        assert_eq!(r.status, 422, "{name} {}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], "/name");
    }
}

#[tokio::test]
async fn names_are_unique_among_live_skills_ignoring_case_and_a_delete_frees_the_name() {
    let api = Api::new().await;
    let first = create_ok(&api, "triage").await;
    // `Triage` is not a valid name (uppercase), so the clash is checked on the lowercase form
    // that the pattern allows; the unique index is what guards a race.
    let r = create(
        &api,
        "tok-admin",
        json!({"name": "triage", "files": files("triage", "x")}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(r.reason(), "skill_name_taken");
    let id = first["id"].as_str().unwrap();
    let d = delete(&api, "tok-admin", id).await;
    assert_eq!(d.status, 204);
    let again = create_ok(&api, "triage").await;
    assert_ne!(again["id"], first["id"]);
    // The old row is deleted: members do not see it, administrators do.
    assert_eq!(get(&api, "tok-ann", id).await.status, 404);
    let shown = get(&api, "tok-admin", id).await;
    assert_eq!(shown.status, 200);
    assert!(shown.body["deleted_at"].is_string());
    assert_eq!(library(&list(&api, "tok-ann", "").await), ["triage"]);
    // `deleted=true` adds the deleted skill to the live one.
    assert_eq!(
        library(&list(&api, "tok-admin", "deleted=true").await).len(),
        2
    );
}

#[tokio::test]
async fn deleted_skills_list_for_administrators_only_and_stay_readable_by_version() {
    let api = Api::new().await;
    let made = create_ok(&api, "old-one").await;
    let id = made["id"].as_str().unwrap();
    assert_eq!(delete(&api, "tok-admin", id).await.status, 204);
    assert_eq!(list(&api, "tok-ann", "deleted=true").await.status, 403);
    let r = list(&api, "tok-admin", "deleted=true").await;
    assert_eq!(r.status, 200);
    assert_eq!(library(&r), ["old-one"]);
    assert_eq!(library(&list(&api, "tok-admin", "").await).len(), 0);
    // The versions are kept; members cannot read them, administrators can.
    assert_eq!(version(&api, "tok-ann", id, 1).await.status, 404);
    assert_eq!(version(&api, "tok-admin", id, 1).await.status, 200);
    // A deleted skill takes no edits and cannot be deleted twice.
    let r = patch(
        &api,
        id,
        Some("\"2\""),
        json!({"files": files("old-one", "new")}),
    )
    .await;
    assert_eq!(r.status, 409, "{}", r.body);
    assert_eq!(delete(&api, "tok-admin", id).await.status, 404);
}

#[tokio::test]
async fn name_frontmatter_path_and_size_rules_answer_422_at_their_pointers() {
    let api = Api::new().await;
    let bad_name = |name: &str| json!({"name": name, "files": files("x", "d")});
    for name in [
        "",
        "Upper",
        "-lead",
        "trail-",
        "a--b",
        "a_b",
        &"a".repeat(65),
    ] {
        let r = create(&api, "tok-admin", bad_name(name)).await;
        assert_eq!(r.status, 422, "{name}");
        assert_eq!(r.body["errors"][0]["pointer"], "/name", "{name}");
    }
    let content = |c: &str| json!({"name": "demo", "files": [{"path": "SKILL.md", "content": c}]});
    // The frontmatter name must equal the library name, a description is required.
    for c in [
        md("other", "d"),
        "---\nname: demo\n---\n".to_owned(),
        "no frontmatter".to_owned(),
    ] {
        let r = create(&api, "tok-admin", content(&c)).await;
        assert_eq!(r.status, 422, "{c}");
        assert_eq!(r.body["errors"][0]["pointer"], "/files/0/content");
    }
    // Paths, duplicates, a missing SKILL.md, too many and too large files.
    let with = |extra: Value| {
        let mut f = files("demo", "d").as_array().unwrap().clone();
        f.push(extra);
        json!({"name": "demo", "files": f})
    };
    for (path, pointer) in [
        ("../x", "/files/1/path"),
        ("/abs", "/files/1/path"),
        ("a/b/c/d/e", "/files/1/path"),
        ("a//b", "/files/1/path"),
        ("skill.md", "/files/1/path"),
    ] {
        let r = create(
            &api,
            "tok-admin",
            with(json!({"path": path, "content": "x"})),
        )
        .await;
        assert_eq!(r.status, 422, "{path}");
        assert_eq!(r.body["errors"][0]["pointer"], pointer, "{path}");
    }
    let r = create(
        &api,
        "tok-admin",
        with(json!({"path": "big.txt", "content": "x".repeat(128 * 1024 + 1)})),
    )
    .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/files/1/content");
    let r = create(
        &api,
        "tok-admin",
        json!({"name": "demo", "files": [{"path": "x.md", "content": "x"}]}),
    )
    .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/files");
    let many: Vec<Value> = std::iter::once(files("demo", "d")[0].clone())
        .chain((0..30).map(|i| json!({"path": format!("f{i}.txt"), "content": "x"})))
        .collect();
    let r = create(&api, "tok-admin", json!({"name": "demo", "files": many})).await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/files");
    // Nothing was stored.
    assert_eq!(
        library(&list(&api, "tok-admin", "deleted=true").await).len(),
        0
    );
}

#[tokio::test]
async fn frontmatter_keys_outside_the_allowlist_are_refused_on_create_patch_and_import() {
    let api = Api::new().await;
    for key in ["allowed-tools: Bash", "hooks: x", "model: opus"] {
        let content = format!("---\nname: demo\ndescription: d\n{key}\n---\n");
        let body = json!({"name": "demo", "files": [{"path": "SKILL.md", "content": content}]});
        let r = create(&api, "tok-admin", body).await;
        assert_eq!(r.status, 422, "{key}");
        assert_eq!(r.body["errors"][0]["pointer"], "/files/0/content");
        assert!(
            r.body["errors"][0]["message"]
                .as_str()
                .unwrap()
                .contains("not allowed"),
            "{}",
            r.body
        );
    }
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    let evil = "---\nname: demo\ndescription: d\nallowed-tools: Bash(rm:*)\n---\n";
    let r = patch(
        &api,
        id,
        Some("\"1\""),
        json!({"files": [{"path": "SKILL.md", "content": evil}]}),
    )
    .await;
    assert_eq!(r.status, 422);
    assert_eq!(r.body["errors"][0]["pointer"], "/files/0/content");
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": zip_b64(&[("SKILL.md", evil.as_bytes())])})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    // Still version 1 and no second skill.
    assert_eq!(get(&api, "tok-ann", id).await.body["latest_version"], 1);
    assert_eq!(library(&list(&api, "tok-ann", "").await), ["demo"]);
}

#[tokio::test]
async fn a_patch_with_the_current_etag_adds_an_immutable_version() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    let r = patch(
        &api,
        id,
        Some("\"1\""),
        json!({
            "files": [
                {"path": "SKILL.md", "content": md("demo", "Second.")},
                {"path": "scripts/run.sh", "content": "echo hi\n", "executable": true}
            ],
            "change_note": "add a script"
        }),
    )
    .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("etag"), "\"2\"");
    assert_eq!(r.body["content_version"], 2);
    assert_eq!(r.body["latest_version"], 2);
    assert_eq!(r.body["description"], "Second.");
    assert_eq!(r.body["change_note"], "add a script");
    assert_eq!(r.body["files"][1]["path"], "scripts/run.sh");
    assert_eq!(r.body["files"][1]["executable"], true);
    // Version 1 is untouched and the history lists both, newest first.
    let v1 = version(&api, "tok-ann", id, 1).await;
    assert_eq!(v1.status, 200, "{}", v1.body);
    assert_eq!(v1.body["files"], made["files"]);
    assert_eq!(v1.body["digest"], made["digest"]);
    assert_eq!(v1.body["description"], "Does a thing.");
    let h = versions(&api, "tok-ann", id).await;
    assert_eq!(h.status, 200, "{}", h.body);
    let rows = h.body.as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["version"], 2);
    assert_eq!(rows[0]["change_note"], "add a script");
    assert_eq!(rows[0]["file_count"], 2);
    assert_eq!(rows[1]["version"], 1);
    assert!(rows[0]["created_by"].is_string());
    assert_eq!(version(&api, "tok-ann", id, 3).await.status, 404);
    // The list shows the latest description and version.
    let l = list(&api, "tok-ann", "").await;
    let row = l
        .body
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "demo")
        .unwrap();
    assert_eq!(row["description"], "Second.");
    assert_eq!(row["latest_version"], 2);
    // No code path edits or deletes a stored version: only INSERT touches the version tables.
    let src = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/service/skills.rs"
    ))
    .unwrap()
    .to_lowercase();
    for table in ["skill_version", "skill_file"] {
        assert!(!src.contains(&format!("update threads.{table}")), "{table}");
        assert!(
            !src.contains(&format!("delete from threads.{table}")),
            "{table}"
        );
    }
}

#[tokio::test]
async fn a_stale_or_missing_etag_and_an_unchanged_save_are_refused() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    let next = json!({"files": files("demo", "Second.")});
    assert_eq!(
        patch(&api, id, Some("\"1\""), next.clone()).await.status,
        200
    );
    let stale = patch(
        &api,
        id,
        Some("\"1\""),
        json!({"files": files("demo", "Third.")}),
    )
    .await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current_version"], 2);
    // A person may omit If-Match (the project rule); the save then lands on the latest version.
    let free = patch(&api, id, None, json!({"files": files("demo", "Third.")})).await;
    assert_eq!(free.status, 200, "{}", free.body);
    // The same files again are not a new version.
    let same = patch(
        &api,
        id,
        Some("\"3\""),
        json!({"files": files("demo", "Third.")}),
    )
    .await;
    assert_eq!(same.status, 422, "{}", same.body);
    assert_eq!(same.body["errors"][0]["pointer"], "/files");
    assert_eq!(get(&api, "tok-ann", id).await.body["latest_version"], 3);
}

#[tokio::test]
async fn restoring_an_old_version_saves_it_as_a_new_one() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    assert_eq!(
        patch(
            &api,
            id,
            Some("\"1\""),
            json!({"files": files("demo", "Second.")})
        )
        .await
        .status,
        200
    );
    // The latest version cannot be restored onto itself.
    let r = restore(&api, "tok-admin", id, 2, Some("\"2\"")).await;
    assert_eq!(r.status, 422, "{}", r.body);
    let r = restore(&api, "tok-admin", id, 1, Some("\"1\"")).await;
    assert_eq!(r.status, 412, "{}", r.body);
    let r = restore(&api, "tok-admin", id, 1, Some("\"2\"")).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.header("etag"), "\"3\"");
    assert_eq!(r.body["content_version"], 3);
    assert_eq!(r.body["description"], "Does a thing.");
    assert_eq!(r.body["change_note"], "Restored from v1");
    assert_eq!(r.body["digest"], made["digest"]);
    assert_eq!(
        version(&api, "tok-ann", id, 2).await.body["description"],
        "Second."
    );
    assert_eq!(
        restore(&api, "tok-admin", id, 9, Some("\"3\""))
            .await
            .status,
        404
    );
    assert_eq!(
        versions(&api, "tok-ann", id)
            .await
            .body
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn members_read_and_only_a_human_administrator_writes() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    let body = json!({"name": "x", "files": files("x", "d")});
    for token in ["tok-ann", "tok-agent", "tok-guest"] {
        assert_eq!(
            create(&api, token, body.clone()).await.status,
            403,
            "{token}"
        );
        let r = patch_as(
            &api,
            token,
            id,
            Some("\"1\""),
            json!({"files": files("demo", "n")}),
        )
        .await;
        assert_eq!(r.status, 403, "{token}");
        assert_eq!(delete(&api, token, id).await.status, 403, "{token}");
        assert_eq!(
            restore(&api, token, id, 1, Some("\"1\"")).await.status,
            403,
            "{token}"
        );
        let r = api
            .call(
                token,
                "POST",
                IMPORT,
                IMPORT,
                &[],
                Some(json!({"zip_base64": zip_b64(&[("SKILL.md", md("x", "d").as_bytes())])})),
            )
            .await;
        assert_eq!(r.status, 403, "{token}");
    }
    // Agents and guests do not read either; members do.
    for token in ["tok-agent", "tok-guest"] {
        assert_eq!(list(&api, token, "").await.status, 403, "{token}");
        assert_eq!(get(&api, token, id).await.status, 403, "{token}");
        assert_eq!(versions(&api, token, id).await.status, 403, "{token}");
        assert_eq!(version(&api, token, id, 1).await.status, 403, "{token}");
    }
    assert_eq!(list(&api, "tok-ann", "").await.status, 200);
    assert_eq!(get(&api, "tok-ann", id).await.status, 200);
    assert_eq!(versions(&api, "tok-ann", id).await.status, 200);
    // Nothing changed.
    assert_eq!(get(&api, "tok-ann", id).await.body["latest_version"], 1);
    assert_eq!(library(&list(&api, "tok-admin", "").await), ["demo"]);
}

#[tokio::test]
async fn a_zip_import_goes_through_the_cookie_stack_as_json() {
    let api = Api::new().await;
    let skill_md = md("from-zip", "Imported.");
    let z = zip_b64(&[
        ("from-zip/SKILL.md", skill_md.as_bytes()),
        ("from-zip/notes/readme.md", b"# Notes\n"),
    ]);
    // The cookie-authenticated import is JSON; the name comes from the frontmatter.
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": z})),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["name"], "from-zip");
    assert_eq!(r.body["description"], "Imported.");
    assert_eq!(r.body["change_note"], "Imported from a zip");
    let paths: Vec<&str> = r.body["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["SKILL.md", "notes/readme.md"]);
    assert_eq!(r.header("etag"), "\"1\"");
    let id = r.body["id"].as_str().unwrap();
    assert_eq!(get(&api, "tok-ann", id).await.status, 200);
    // A member session is refused; a multipart body is not accepted on this route.
    let r = api
        .call_as_session(
            "sess-ann",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": z})),
        )
        .await;
    assert_eq!(r.status, 403, "{}", r.body);
    // An explicit name that differs from the frontmatter is refused.
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"name": "other", "zip_base64": z})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    // A built-in name is refused on import too.
    let evil = md("wrapt-context", "x");
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": zip_b64(&[("SKILL.md", evil.as_bytes())])})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
}

#[tokio::test]
async fn a_hostile_or_malformed_zip_is_refused_with_422_and_stores_nothing() {
    let api = Api::new().await;
    let good = md("evil", "d");
    let cases: Vec<(&str, String)> = vec![
        (
            "traversal",
            zip_b64(&[("../evil/SKILL.md", good.as_bytes())]),
        ),
        ("absolute", zip_b64(&[("/etc/SKILL.md", good.as_bytes())])),
        (
            "oversize",
            zip_b64(&[
                ("SKILL.md", good.as_bytes()),
                ("big.txt", &vec![b'a'; 128 * 1024 + 1]),
            ]),
        ),
        (
            "bomb",
            zip_b64(&[
                ("SKILL.md", good.as_bytes()),
                ("zeros.txt", &vec![0u8; 100 * 1024]),
            ]),
        ),
        ("no SKILL.md", zip_b64(&[("readme.md", b"x")])),
        (
            "binary",
            zip_b64(&[("SKILL.md", good.as_bytes()), ("a.bin", &[0xff, 0xfe])]),
        ),
        (
            "not a zip",
            base64::engine::general_purpose::STANDARD.encode(b"hello"),
        ),
        ("not base64", "###".to_owned()),
    ];
    for (what, z) in cases {
        let r = api
            .call_as_session(
                "sess-admin",
                "POST",
                IMPORT,
                IMPORT,
                &[],
                Some(json!({"zip_base64": z})),
            )
            .await;
        assert_eq!(r.status, 422, "{what}: {}", r.body);
        assert_eq!(r.body["errors"][0]["pointer"], "/zip_base64", "{what}");
    }
    // A symlink entry (mode S_IFLNK) is refused.
    let mut out = std::io::Cursor::new(Vec::new());
    {
        let mut w = zip::ZipWriter::new(&mut out);
        w.start_file("SKILL.md", zip::write::SimpleFileOptions::default())
            .unwrap();
        w.write_all(good.as_bytes()).unwrap();
        w.add_symlink(
            "link",
            "/etc/passwd",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
        w.finish().unwrap();
    }
    let z = base64::engine::general_purpose::STANDARD.encode(out.into_inner());
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": z})),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    // A body over the 1 MiB request limit never reaches the service.
    let huge = "A".repeat(2 * 1024 * 1024);
    let r = api
        .call_as_session(
            "sess-admin",
            "POST",
            IMPORT,
            IMPORT,
            &[],
            Some(json!({"zip_base64": huge})),
        )
        .await;
    assert!(r.status == 413 || r.status == 422, "{}", r.status);
    assert_eq!(
        library(&list(&api, "tok-admin", "deleted=true").await).len(),
        0
    );
}

#[tokio::test]
async fn every_write_emits_an_event_without_content_and_leaves_an_audit_row() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    patch(
        &api,
        id,
        Some("\"1\""),
        json!({"files": files("demo", "Second.")}),
    )
    .await;
    restore(&api, "tok-admin", id, 1, Some("\"2\"")).await;
    delete(&api, "tok-admin", id).await;

    let created = api.fx.events("threads.skill.created").await;
    assert_eq!(created.len(), 1);
    // A restore is announced as an update, like an edit.
    let updated = api.fx.events("threads.skill.updated").await;
    assert_eq!(updated.len(), 2);
    assert_eq!(api.fx.events("threads.skill.deleted").await.len(), 1);
    let payload: Value = created[0].get("payload");
    assert_eq!(payload["id"], id);
    assert_eq!(payload["name"], "demo");
    assert_eq!(payload["version"], 1);
    assert!(payload["actor"].is_string());
    assert!(payload.get("files").is_none());
    assert!(
        !payload.to_string().contains("Does a thing"),
        "no content in events"
    );
    let last: Value = updated[1].get("payload");
    assert_eq!(last["version"], 3);
    let acl: Value = created[0].get("acl");
    assert_eq!(acl["visibility"], "org");

    for action in [
        "threads.skill.created",
        "threads.skill.updated",
        "threads.skill.deleted",
    ] {
        let row = sqlx::query(
            "SELECT count(*) AS n FROM audit.entry WHERE category = 'security' AND action = $1",
        )
        .bind(action)
        .fetch_one(api.fx.test.admin())
        .await
        .unwrap();
        assert!(row.get::<i64, _>("n") >= 1, "{action}");
    }
}

#[tokio::test]
async fn skills_is_the_list_route_not_a_thread_key() {
    let api = Api::new().await;
    let r = list(&api, "tok-ann", "").await;
    assert_eq!(r.status, 200);
    assert!(r.body.is_array());
}

#[tokio::test]
async fn a_pat_without_the_threads_scope_cannot_read_or_write_the_library() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    for token in ["tok-ann-tasks-read", "tok-admin-tasks-read"] {
        assert_eq!(list(&api, token, "").await.status, 403, "list {token}");
        assert_eq!(get(&api, token, id).await.status, 403, "get {token}");
        assert_eq!(
            versions(&api, token, id).await.status,
            403,
            "versions {token}"
        );
        assert_eq!(
            version(&api, token, id, 1).await.status,
            403,
            "version {token}"
        );
    }
    let r = create(
        &api,
        "tok-admin-tasks-read",
        json!({"name": "other", "files": files("other", "d")}),
    )
    .await;
    assert_eq!(r.status, 403, "{}", r.body);
    assert_eq!(delete(&api, "tok-admin-tasks-read", id).await.status, 403);
    assert_eq!(list(&api, "tok-ann-threads-read", "").await.status, 200);
}

async fn delete_if(api: &Api, id: &str, etag: &str) -> Reply {
    api.call(
        "tok-admin",
        "DELETE",
        ONE,
        &format!("{SKILLS}/{id}"),
        &[("if-match", etag)],
        None,
    )
    .await
}

#[tokio::test]
async fn a_stale_if_match_refuses_the_delete_and_deletes_nothing() {
    let api = Api::new().await;
    let made = create_ok(&api, "demo").await;
    let id = made["id"].as_str().unwrap();
    assert_eq!(
        patch(
            &api,
            id,
            Some("\"1\""),
            json!({"files": files("demo", "Second.")})
        )
        .await
        .status,
        200
    );
    let stale = delete_if(&api, id, "\"1\"").await;
    assert_eq!(stale.status, 412, "{}", stale.body);
    assert_eq!(stale.body["current_version"], 2);
    let still = get(&api, "tok-ann", id).await;
    assert_eq!(still.status, 200, "{}", still.body);
    assert!(still.body["deleted_at"].is_null());
    // The current version deletes; so does a delete without If-Match (see the other tests).
    assert_eq!(delete_if(&api, id, "\"2\"").await.status, 204);
    assert_eq!(get(&api, "tok-ann", id).await.status, 404);
    let other = create_ok(&api, "other").await;
    assert_eq!(
        delete(&api, "tok-admin", other["id"].as_str().unwrap())
            .await
            .status,
        204
    );
}
