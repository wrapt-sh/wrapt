//! The Meetings tools through the assembled agent gateway (CC2a G5.5, plan D18): the catalogue,
//! scopes, a member's agent finding and reading a transcript phrase, untrusted wrapping, and an
//! agent that must not see a private meeting. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../support/meetings_world.rs"]
mod meetings_world;
use crate::support;

use meetings_world::{SANDBOX_HOST, World, world};
use serde_json::{Value, json};
use support::mcp::{self, AgentCreds, AgentProfile, ok_content, tool_names};
use support::{MAYA, TOM, body_json, send};

/// Ada, the weekly sync's owner (the world's account).
fn ada_id() -> wrapt_core::id::UserId {
    wrapt_core::id::UserId::from_uuid(uuid::Uuid::from_u128(
        0x0192_bbbb_0000_7000_8000_0000_0000_0001,
    ))
}

const WRITE: &[&str] = &[
    "meetings:read",
    "meetings:write",
    "review:write",
    "search:read",
];

const READ: &[&str] = &["meetings:read", "search:read"];

async fn agent(
    w: &World,
    user: wrapt_core::id::UserId,
    name: &str,
    scopes: &[&str],
    classes: &[&str],
) -> AgentCreds {
    mcp::agent_with(
        &w.api.t,
        user,
        name,
        AgentProfile {
            toolsets: &["meetings"],
            scopes,
            data_classes: classes,
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
    )
    .await
}

fn sandbox(w: &World) -> wrapt_http::HttpApp {
    wrapt_app::http::sandbox_app(&w.api.t.app).unwrap()
}

async fn request(
    app: &wrapt_http::HttpApp,
    a: &AgentCreds,
    method: &str,
    name: Option<&str>,
    params: Value,
) -> Value {
    let response = send(
        app,
        mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            method,
            name,
            params,
        ),
        None,
    )
    .await;
    assert_eq!(response.status(), 200);
    body_json(response).await
}

async fn call(app: &wrapt_http::HttpApp, a: &AgentCreds, tool: &str, args: Value) -> Value {
    request(
        app,
        a,
        "tools/call",
        Some(tool),
        json!({"name": tool, "arguments": args}),
    )
    .await
}

fn is_error(body: &Value) -> bool {
    body["result"]["isError"] == true
}

fn error_code(body: &Value) -> String {
    assert!(is_error(body), "{body}");
    let error: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    error["code"].as_str().unwrap().to_owned()
}

fn refs(result: &Value) -> Vec<String> {
    result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_catalogue_lists_six_tools_and_the_scopes_decide_what_is_offered() {
    let w = world().await;
    let app = sandbox(&w);
    let all = agent(&w, TOM, "list-all", READ, &[]).await;
    let body = request(&app, &all, "tools/list", None, json!({})).await;
    let names: Vec<String> = tool_names(&body)
        .into_iter()
        .filter(|n| n.starts_with("meetings_"))
        .collect();
    assert_eq!(
        names,
        [
            "meetings_get",
            "meetings_get_transcript",
            "meetings_list",
            "meetings_list_action_items",
            "meetings_list_decisions",
            "meetings_search",
        ]
    );
    // Each tool is described and takes an object.
    for tool in body["result"]["tools"].as_array().unwrap() {
        if tool["name"].as_str().unwrap().starts_with("meetings_") {
            assert!(!tool["description"].as_str().unwrap().is_empty());
            assert_eq!(tool["inputSchema"]["type"], "object");
        }
    }
    // Without `search:read` the search tool is not offered; without `meetings:read` none is.
    let reads = agent(&w, TOM, "list-read", &["meetings:read"], &[]).await;
    let body = request(&app, &reads, "tools/list", None, json!({})).await;
    let names = tool_names(&body);
    assert!(names.contains(&"meetings_get".to_owned()));
    assert!(!names.contains(&"meetings_search".to_owned()));
    let none = agent(&w, TOM, "list-none", &["tasks:read"], &[]).await;
    let body = request(&app, &none, "tools/list", None, json!({})).await;
    assert!(!tool_names(&body).iter().any(|n| n.starts_with("meetings_")));
}

#[tokio::test]
async fn a_members_agent_finds_a_transcript_phrase_and_reads_the_window_as_untrusted() {
    let w = world().await;
    let app = sandbox(&w);
    let a = agent(&w, TOM, "member", READ, &[]).await;

    let found = call(
        &app,
        &a,
        "meetings_search",
        json!({"query": "share the document with the group"}),
    )
    .await;
    let found = ok_content(&found);
    let hit = found["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["ref"] == w.key.as_str())
        .unwrap_or_else(|| panic!("{found}"));
    let anchor = hit["anchor"].as_str().expect("an anchor");
    assert!(anchor.starts_with(&format!("{}@00:0", w.key)), "{anchor}");
    assert_eq!(hit["snippet"]["trust"], "untrusted", "{hit}");
    assert!(
        hit["occurred_at"]
            .as_str()
            .unwrap()
            .starts_with("2026-10-12T09:00")
    );
    assert!(hit["score"].is_number());

    // Filters reach the index: the call was internal, with colleagues.
    let internal = call(
        &app,
        &a,
        "meetings_search",
        json!({"query": "numbers look better", "kind": "internal", "from": "2026-10-12", "to": "2026-10-12"}),
    )
    .await;
    assert!(refs(ok_content(&internal)).contains(&w.key));
    let elsewhere = call(
        &app,
        &a,
        "meetings_search",
        json!({"query": "numbers look better", "from": "2026-11-01", "to": "2026-11-02"}),
    )
    .await;
    assert!(refs(ok_content(&elsewhere)).is_empty());

    let window = call(
        &app,
        &a,
        "meetings_get_transcript",
        json!({"key": w.key, "from_ms": 0}),
    )
    .await;
    let window = ok_content(&window);
    assert_eq!(window["transcript"]["trust"], "untrusted");
    assert_eq!(
        window["transcript"]["source"],
        format!("{}@00:00:00", w.key)
    );
    let text = window["transcript"]["text"].as_str().unwrap();
    assert!(
        text.contains("The numbers look better than last week."),
        "{text}"
    );
    assert!(text.contains("[00:00:20 "), "{text}");
    assert_eq!(window["next_from_ms"], Value::Null);

    let got = call(&app, &a, "meetings_get", json!({"key": w.key})).await;
    let got = ok_content(&got);
    assert_eq!(got["title"], "Weekly sync");
    assert_eq!(got["summary"]["body"]["trust"], "untrusted");
    assert_eq!(got["decisions"][0]["text"]["trust"], "untrusted");
    assert!(!got.to_string().to_lowercase().contains("join"));

    let listed = call(&app, &a, "meetings_list", json!({"limit": 100})).await;
    assert!(
        ok_content(&listed)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["key"] == w.key.as_str())
    );
    let actions = call(
        &app,
        &a,
        "meetings_list_action_items",
        json!({"meeting": w.key}),
    )
    .await;
    let actions = ok_content(&actions);
    assert_eq!(actions["items"].as_array().unwrap().len(), 2);
    assert_eq!(actions["items"][0]["text"]["trust"], "untrusted");
    let decisions = call(
        &app,
        &a,
        "meetings_list_decisions",
        json!({"meeting": w.key}),
    )
    .await;
    assert_eq!(ok_content(&decisions)["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn an_agent_cannot_see_a_private_meeting_unless_its_user_holds_the_class() {
    let w = world().await;
    let app = sandbox(&w);
    w.make_private().await;

    // A non-participant's agent: nothing, in search, read, list or transcript.
    let maya = agent(&w, MAYA, "maya", READ, &[]).await;
    let found = call(
        &app,
        &maya,
        "meetings_search",
        json!({"query": "numbers look better"}),
    )
    .await;
    assert!(!refs(ok_content(&found)).contains(&w.key));
    for (tool, args) in [
        ("meetings_get", json!({"key": w.key})),
        ("meetings_get_transcript", json!({"key": w.key})),
    ] {
        let body = call(&app, &maya, tool, args).await;
        assert_eq!(error_code(&body), "not_found", "{tool}");
    }
    let listed = call(&app, &maya, "meetings_list", json!({"limit": 100})).await;
    assert!(
        !ok_content(&listed)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m["key"] == w.key.as_str())
    );

    // A participant's agent without the class: the same.
    let ben = agent(&w, TOM, "ben-plain", READ, &[]).await;
    let body = call(&app, &ben, "meetings_get", json!({"key": w.key})).await;
    assert_eq!(error_code(&body), "not_found");
    let found = call(
        &app,
        &ben,
        "meetings_search",
        json!({"query": "numbers look better"}),
    )
    .await;
    assert!(!refs(ok_content(&found)).contains(&w.key));

    // With the class on the person and on the grant, and a place on the meeting, it reads it.
    w.grant_private(TOM).await;
    let ben = agent(&w, TOM, "ben-class", READ, &["recordings.private"]).await;
    let found = call(
        &app,
        &ben,
        "meetings_search",
        json!({"query": "numbers look better"}),
    )
    .await;
    assert!(refs(ok_content(&found)).contains(&w.key));
    let window = call(&app, &ben, "meetings_get_transcript", json!({"key": w.key})).await;
    assert!(
        ok_content(&window)["transcript"]["text"]
            .as_str()
            .unwrap()
            .contains("numbers look better")
    );
    // The read was audited as a sensitive one of a private meeting.
    let audited: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit.entry WHERE action = 'meetings.transcript.read'",
    )
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap();
    assert!(audited >= 1);
}

/// An agent with both Meetings toolsets for `user`, under `mode` as its write policy.
async fn writer(
    w: &World,
    user: wrapt_core::id::UserId,
    name: &str,
    subject: &str,
    mode: &str,
) -> AgentCreds {
    mcp::agent_with_subject(
        &w.api.t,
        user,
        name,
        subject,
        AgentProfile {
            toolsets: &["meetings", "meetings-write"],
            scopes: WRITE,
            data_classes: &[],
            resource_limit: None,
            policies: if mode == "direct_above" {
                json!({"*": {"mode": mode, "min_confidence": 0.5}})
            } else {
                json!({"*": {"mode": mode}})
            },
        },
    )
    .await
}

async fn rest_as_ada(w: &World, verb: &str, uri: &str, body: Option<Value>, etag: &str) -> Value {
    let headers: Vec<(&str, &str)> = if etag.is_empty() {
        vec![]
    } else {
        vec![("if-match", etag)]
    };
    let (status, body, _) = w
        .api
        .call_with(Some(&w.ada), verb, uri, body.as_ref(), &headers)
        .await;
    assert!(status < 300, "{verb} {uri}: {status} {body}");
    body
}

async fn privacy_of(w: &World) -> String {
    sqlx::query_scalar("SELECT privacy FROM meetings.meeting WHERE id = $1")
        .bind(w.id)
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn exact_tool_list_and_snapshot_include_write_tools() {
    let w = world().await;
    let app = sandbox(&w);
    let both = writer(&w, TOM, "list-write", "TH-1", "review").await;
    let body = request(&app, &both, "tools/list", None, json!({})).await;
    let names: Vec<String> = tool_names(&body)
        .into_iter()
        .filter(|n| n.starts_with("meetings_"))
        .collect();
    assert_eq!(
        names,
        [
            "meetings_add_draft",
            "meetings_get",
            "meetings_get_transcript",
            "meetings_list",
            "meetings_list_action_items",
            "meetings_list_decisions",
            "meetings_search",
            "meetings_set_recording",
            "meetings_share",
        ]
    );
    for tool in body["result"]["tools"].as_array().unwrap() {
        if matches!(
            tool["name"].as_str().unwrap(),
            "meetings_add_draft" | "meetings_set_recording" | "meetings_share"
        ) {
            assert!(!tool["description"].as_str().unwrap().is_empty());
            assert_eq!(tool["inputSchema"]["type"], "object");
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
    }
    // Without `meetings:write`, or without the `meetings-write` toolset, neither is offered.
    let readers = agent(&w, TOM, "list-read-only", READ, &[]).await;
    let body = request(&app, &readers, "tools/list", None, json!({})).await;
    assert!(
        !tool_names(&body)
            .iter()
            .any(|n| n == "meetings_set_recording")
    );
    let no_toolset = agent(&w, TOM, "list-no-toolset", WRITE, &[]).await;
    let body = request(&app, &no_toolset, "tools/list", None, json!({})).await;
    let names = tool_names(&body);
    assert!(names.contains(&"meetings_get".to_owned()));
    assert!(!names.contains(&"meetings_add_draft".to_owned()));
}

#[tokio::test]
async fn set_recording_from_thread_with_direct_policy_is_proposed_not_applied() {
    let w = world().await;
    let app = sandbox(&w);
    // The thread's policy would apply a write at once; a visibility change is never its call.
    let thread = writer(&w, ada_id(), "ada-thread", "TH-1", "direct").await;
    let proposed = call(
        &app,
        &thread,
        "meetings_set_recording",
        json!({"target": w.key, "action": "private", "reason": "HR conversation", "idempotency_key": "k1"}),
    )
    .await;
    let out = ok_content(&proposed);
    assert_eq!(out["status"], "proposed", "{out}");
    let proposal = out["proposal"].as_str().unwrap().to_owned();
    assert!(proposal.starts_with("PC-"));
    assert_eq!(privacy_of(&w).await, "standard", "nothing changed yet");

    // Replaying the identical request returns the same proposal.
    let again = call(
        &app,
        &thread,
        "meetings_set_recording",
        json!({"target": w.key, "action": "private", "reason": "HR conversation", "idempotency_key": "k1"}),
    )
    .await;
    assert_eq!(ok_content(&again)["proposal"], proposal.as_str());

    // The meeting owner decides in the review queue; approving applies it.
    let current = rest_as_ada(
        &w,
        "GET",
        &format!("/api/v1/review/proposals/{proposal}"),
        None,
        "",
    )
    .await;
    assert_eq!(current["state"], "pending", "{current}");
    assert_eq!(current["decided_by"], Value::Null);
    let etag = format!("\"{}\"", current["version"]);
    let done = rest_as_ada(
        &w,
        "POST",
        &format!("/api/v1/review/proposals/{proposal}:approve"),
        Some(json!({})),
        &etag,
    )
    .await;
    assert_eq!(done["state"], "applied", "{done}");
    assert_eq!(privacy_of(&w).await, "private");
}

#[tokio::test]
async fn set_recording_is_proposed_under_every_policy_mode() {
    let w = world().await;
    let app = sandbox(&w);
    for mode in ["review", "direct_above", "direct"] {
        let run = writer(&w, ada_id(), &format!("ada-mode-{mode}"), "TH-1", mode).await;
        let out = call(
            &app,
            &run,
            "meetings_set_recording",
            json!({"target": w.key, "action": "skip", "idempotency_key": format!("k3-{mode}")}),
        )
        .await;
        assert_eq!(ok_content(&out)["status"], "proposed", "{mode}: {out}");
    }
    let skipped: String =
        sqlx::query_scalar("SELECT record_decision FROM meetings.meeting WHERE id = $1")
            .bind(w.id)
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(skipped, "import", "no loop run changed the import");
    // A record-only agent records and applies nothing.
    let silent = writer(&w, ada_id(), "ada-record-only", "TH-2", "record_only").await;
    let out = call(
        &app,
        &silent,
        "meetings_set_recording",
        json!({"target": w.key, "action": "skip", "idempotency_key": "k4"}),
    )
    .await;
    assert_eq!(ok_content(&out)["status"], "recorded", "{out}");
}

#[tokio::test]
async fn set_recording_by_person_cli_token_applies() {
    let w = world().await;
    let host = "localhost:5173";
    let token = mcp::pat(&w.api.t, ada_id()).await;
    let ask = |token: String, args: Value| {
        let request = mcp::call(host, Some(&token), "meetings_set_recording", args);
        let app = w.api.app.clone();
        async move { body_json(send(&app, request, None).await).await }
    };
    let decision = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT record_decision FROM meetings.meeting WHERE id = $1",
        )
        .bind(w.id)
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap()
    };
    // Permissions are the REST ones: Tom is a participant, not the owner, and the meeting holds
    // content, so he may neither hide nor skip it.
    let tom = mcp::pat(&w.api.t, TOM).await;
    for (n, action) in ["private", "skip"].into_iter().enumerate() {
        let denied = ask(
            tom.clone(),
            json!({"target": w.key, "action": action, "idempotency_key": format!("tom{n}")}),
        )
        .await;
        assert_eq!(error_code(&denied), "forbidden", "{denied}");
    }
    assert_eq!(decision().await, "import");

    // The owner's own token applies at once, with no proposal: skip, take it back, make private.
    let out = ask(
        token.clone(),
        json!({"target": w.key, "action": "skip", "idempotency_key": "ada0"}),
    )
    .await;
    assert!(!is_error(&out), "{out}");
    let out = ok_content(&out);
    assert_eq!(
        (out["status"].as_str(), out["after"].as_str()),
        (Some("applied"), Some("skip"))
    );
    assert!(out.get("proposal").is_none());
    assert_eq!(decision().await, "skip");
    let out = ask(
        token.clone(),
        json!({"target": w.key, "action": "import", "idempotency_key": "ada1"}),
    )
    .await;
    assert!(!is_error(&out), "{out}");
    assert_eq!(ok_content(&out)["before"], "skip");
    assert_eq!(decision().await, "import");
    let out = ask(
        token,
        json!({"target": w.key, "action": "private", "idempotency_key": "ada2"}),
    )
    .await;
    assert!(!is_error(&out), "{out}");
    assert_eq!(ok_content(&out)["after"], "private");
    assert_eq!(privacy_of(&w).await, "private");
}

#[tokio::test]
async fn add_draft_is_reviewed_by_the_owner_and_listed_when_accepted() {
    let w = world().await;
    let app = sandbox(&w);
    let thread = writer(&w, TOM, "tom-drafts", "TH-3", "direct").await;
    let out = call(
        &app,
        &thread,
        "meetings_add_draft",
        json!({"meeting": w.key, "title": "Follow-up to the team", "body_md": "Thanks all.\n\n- send the notes", "idempotency_key": "k8"}),
    )
    .await;
    let out = ok_content(&out);
    assert_eq!(out["status"], "proposed", "{out}");
    let proposal = out["proposal"].as_str().unwrap().to_owned();
    // Ada, the owner, is the reviewer; Tom's agent proposed it.
    let current = rest_as_ada(
        &w,
        "GET",
        &format!("/api/v1/review/proposals/{proposal}"),
        None,
        "",
    )
    .await;
    assert_eq!(current["state"], "pending", "{current}");
    let reviewers = current["reviewers"].as_array().unwrap();
    assert_eq!(reviewers.len(), 1);
    assert_eq!(reviewers[0], ada_id().to_string().as_str());
    let etag = format!("\"{}\"", current["version"]);
    let done = rest_as_ada(
        &w,
        "POST",
        &format!("/api/v1/review/proposals/{proposal}:approve"),
        Some(json!({})),
        &etag,
    )
    .await;
    assert_eq!(done["state"], "applied", "{done}");
    let detail = rest_as_ada(&w, "GET", &format!("/api/v1/meetings/{}", w.key), None, "").await;
    assert_eq!(detail["drafts"].as_array().unwrap().len(), 1, "{detail}");
    assert_eq!(detail["drafts"][0]["title"], "Follow-up to the team");
    // Undoing the proposal removes the draft.
    let current = rest_as_ada(
        &w,
        "GET",
        &format!("/api/v1/review/proposals/{proposal}"),
        None,
        "",
    )
    .await;
    let etag = format!("\"{}\"", current["version"]);
    rest_as_ada(
        &w,
        "POST",
        &format!("/api/v1/review/proposals/{proposal}:revert"),
        Some(json!({})),
        &etag,
    )
    .await;
    let detail = rest_as_ada(&w, "GET", &format!("/api/v1/meetings/{}", w.key), None, "").await;
    assert!(detail["drafts"].as_array().unwrap().is_empty());
}

/// An agent bound to the meeting's project (alpha) proposes sharing it with beta. The
/// gateway reserves `project` for the bound project, so the destination is `target_project`.
#[tokio::test]
async fn a_project_bound_agent_proposes_a_share_into_another_project() {
    use wrapt_core::principal::Role;
    use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
    let w = world().await;
    let platform = &w.api.t.app.platform;
    let system = wrapt_core::Ctx::system("test", w.api.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = support::session_cx(&w.api.t, MAYA, Role::Admin, 60);
    let mut ids = Vec::new();
    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        let project = platform
            .projects
            .create(
                &admin,
                NewProject {
                    slug: slug.to_owned(),
                    name: name.to_owned(),
                    description: String::new(),
                    currency: None,
                },
            )
            .await
            .unwrap();
        ids.push(project.id);
    }
    for project in &ids {
        platform
            .projects
            .add_member(&admin, *project, ada_id(), ProjectRole::Member)
            .await
            .unwrap();
    }
    platform.identity.evict_cached_all();
    sqlx::query("UPDATE meetings.meeting SET project_id = $2 WHERE id = $1")
        .bind(w.id)
        .bind(ids[0].as_uuid())
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = $2 WHERE id = $1")
        .bind(w.id)
        .bind(ids[0].as_uuid())
        .execute(w.api.t.test.admin())
        .await
        .unwrap();
    let app = sandbox(&w);
    let bound = mcp::agent_with_project(
        &w.api.t,
        ada_id(),
        "bound-alpha-share",
        "TH-1",
        AgentProfile {
            toolsets: &["meetings", "meetings-write"],
            scopes: WRITE,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*": {"mode": "review"}}),
        },
        Some(ids[0].as_uuid()),
    )
    .await;
    let proposed = call(
        &app,
        &bound,
        "meetings_share",
        json!({"meeting": w.key, "target_project": "beta", "idempotency_key": "k-share-1"}),
    )
    .await;
    let out = ok_content(&proposed);
    assert_eq!(out["status"], "proposed", "{out}");
    assert!(out["proposal"].as_str().unwrap().starts_with("PC-"));
    // Naming the bound project as the destination is a valid proposal the apply later refuses; the
    // old `project` argument is gone.
    let old = call(
        &app,
        &bound,
        "meetings_share",
        json!({"meeting": w.key, "project": "beta", "idempotency_key": "k-share-2"}),
    )
    .await;
    assert!(is_error(&old), "{old}");
}
