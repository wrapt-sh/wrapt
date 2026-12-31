//! Notes tools through the assembled gateway: policies, replay, attribution and read budgets.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::documents;
use crate::support;

use documents::{BUDGET, HOST, World, chars, error_code};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, body_json,
    mcp::{self, ok_content, tool_names},
    send,
};
use wrapt_core::principal::{LimitedEntity, ResourceLimit};

const SCOPES: &[&str] = &[
    "notes:read",
    "search:read",
    "comments:read",
    "links:read",
    "threads:read",
];

fn keys(result: &Value) -> Vec<String> {
    result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["key"].as_str().unwrap().into())
        .collect()
}

#[tokio::test]
async fn tools_list_profiles_and_default_pat_snapshots() {
    let w = World::new().await;
    for (profile, sets, scopes, count) in [
        ("notes_agent", vec!["notes"], SCOPES.to_vec(), 3),
        (
            "notes_writer",
            vec!["notes", "notes-write"],
            [SCOPES, &["notes:write"]].concat(),
            7,
        ),
        (
            "notes_read_only_scope",
            vec!["notes"],
            vec!["notes:read"],
            2,
        ),
        ("without_notes", vec!["core"], SCOPES.to_vec(), 0),
    ] {
        let a = w.agent(profile, &sets, &scopes, "review", None).await;
        let body = w.agent_request(&a, "tools/list", None, json!({})).await;
        let tools: Vec<_> = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"].as_str().unwrap().starts_with("notes_"))
            .collect();
        assert_eq!(tools.len(), count);
        insta::assert_json_snapshot!(profile, tools);
    }
    let body = body_json(send(&w.app, mcp::list(HOST, Some(&w.token)), None).await).await;
    assert!(tool_names(&body).contains(&"notes_get".into()));
    let tools: Vec<_> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["name"].as_str().unwrap().starts_with("notes_"))
        .collect();
    insta::assert_json_snapshot!("notes_default_pat", tools);
}

#[tokio::test]
async fn search_finds_pages_and_sections_through_the_production_indexer_and_pages() {
    let w = World::new().await;
    let space = w.space().await;
    let page = w
        .page(
            &space,
            "Fictional roadmap",
            &format!(
                "{}\n\n# Marsupials\n\nquokka strategy",
                "lorem ".repeat(5500)
            ),
            None,
        )
        .await;
    let other = w
        .page(&space, "Fictional roadmap two", "other words", None)
        .await;
    w.drain().await;
    let a = w
        .agent("notes-search", &["notes"], SCOPES, "review", None)
        .await;
    let title = w
        .agent_call(&a, "notes_search", json!({"query":"roadmap","limit":1}))
        .await;
    let first = ok_content(&title);
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert_eq!(first["truncated"], true);
    let next = w
        .agent_call(
            &a,
            "notes_search",
            json!({"query":"roadmap","limit":1,"cursor":first["next_cursor"]}),
        )
        .await;
    let mut found = keys(first);
    found.extend(keys(ok_content(&next)));
    found.sort();
    let mut expected = vec![
        page["key"].as_str().unwrap().to_owned(),
        other["key"].as_str().unwrap().to_owned(),
    ];
    expected.sort();
    assert_eq!(found, expected);
    let body = w
        .agent_call(&a, "notes_search", json!({"query":"quokka"}))
        .await;
    let result = ok_content(&body);
    assert_eq!(keys(result), vec![page["key"].as_str().unwrap()]);
    let hit = &result["items"][0];
    assert!(
        hit["anchor"]
            .as_str()
            .unwrap()
            .starts_with(&format!("{}#", page["key"].as_str().unwrap()))
    );
    assert_eq!(hit["kind"], "note");
    assert_eq!(hit["snippet"]["trust"], "untrusted");
    assert_eq!(hit["snippet"]["source"], page["key"]);
    assert!(hit["snippet"]["text"].as_str().unwrap().contains("quokka"));
}

#[tokio::test]
async fn visibility_data_classes_and_resource_limits_narrow_reads() {
    let w = World::new().await;
    let spaces = w.rest("GET", "/api/v1/notes/spaces", None).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let secret = w
        .page(private, "Fictional private okapi", "okapi hidden", None)
        .await;
    let space = w.space().await;
    let classified = w
        .page(&space, "Fictional classified okapi", "okapi pii", None)
        .await;
    let visible = w
        .page(&space, "Fictional visible okapi", "okapi ordinary", None)
        .await;
    for sql in [
        "UPDATE notes.note SET data_class='crm.pii' WHERE id=$1::uuid",
        "UPDATE graph.entity SET data_class='crm.pii' WHERE id=$1::uuid",
    ] {
        // Fixture classification through the admin test connection; production tools never bypass ACLs.
        sqlx::query(sql)
            .bind(classified["id"].as_str().unwrap())
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    w.drain().await;
    let a = w
        .agent("notes-visible", &["notes"], SCOPES, "review", None)
        .await;
    for page in [&secret, &classified] {
        assert_eq!(
            error_code(
                &w.agent_call(&a, "notes_get", json!({"key":page["key"]}))
                    .await
            ),
            "not_found"
        );
    }
    let body = w
        .agent_call(&a, "notes_search", json!({"query":"okapi"}))
        .await;
    assert_eq!(
        keys(ok_content(&body)),
        vec![visible["key"].as_str().unwrap()]
    );
    let limited = w
        .agent(
            "notes-limited",
            &["notes"],
            SCOPES,
            "review",
            Some(ResourceLimit::new([LimitedEntity {
                id: visible["id"].as_str().unwrap().parse().unwrap(),
                module: "notes".to_owned(),
                reference: visible["key"].as_str().unwrap().parse().unwrap(),
            }])),
        )
        .await;
    let another = w.page(&space, "Other okapi", "okapi", None).await;
    w.drain().await;
    assert_eq!(
        error_code(
            &w.agent_call(&limited, "notes_get", json!({"key":another["key"]}))
                .await
        ),
        "not_found"
    );
    let body = w
        .agent_call(&limited, "notes_search", json!({"query":"okapi"}))
        .await;
    assert_eq!(
        keys(ok_content(&body)),
        vec![visible["key"].as_str().unwrap()]
    );
    assert_eq!(
        error_code(&w.call("notes_get", json!({"key":"N-999999"})).await),
        "not_found"
    );
}

#[tokio::test]
async fn get_properties_sections_block_ids_comments_and_visible_backlinks() {
    let w = World::new().await;
    let space = w.space().await;
    let page = w
        .page(
            &space,
            "Fictional specification",
            "# Intro\n\nalpha\n\n# Details\n\nbeta",
            None,
        )
        .await;
    let key = page["key"].as_str().unwrap();
    let backlink = w
        .page(
            &space,
            "Fictional reference",
            &format!("Read [[{key}]]."),
            None,
        )
        .await;
    let spaces = w.rest("GET", "/api/v1/notes/spaces", None).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let hidden = w
        .page(
            private,
            "Fictional hidden backlink",
            &format!("Read [[{key}]]"),
            None,
        )
        .await;
    let task = w.task().await;
    w.rest(
        "POST",
        &format!("/api/v1/notes/{key}:attach"),
        Some(json!({"target":task["key"]})),
    )
    .await;
    w.call(
        "comments_create",
        json!({"subject":key,"body_md":"Fictional discussion","idempotency_key":"include-comment"}),
    )
    .await;
    let body = w
        .call(
            "notes_get",
            json!({"key":key,"include":["comments","backlinks"]}),
        )
        .await;
    let result = ok_content(&body);
    assert_eq!(result["key"], key);
    assert_eq!(result["title"], "Fictional specification");
    assert_eq!(result["space"]["id"], space);
    assert_eq!(result["space"]["name"], "Fictional product");
    assert_eq!(result["owner"]["id"], json!(MAYA));
    assert!(result["owner"]["name"].is_string());
    assert!(result["version"].is_number() && result["doc_version"].is_number());
    assert_eq!(result["attached_refs"][0]["ref"], task["key"]);
    assert_eq!(result["body"]["trust"], "untrusted");
    assert_eq!(result["body"]["source"], key);
    assert_eq!(
        result["comments"]["comments"][0]["body"]["trust"],
        "untrusted"
    );
    assert_eq!(result["comments"]["comments"][0]["body"]["source"], key);
    assert!(
        result["backlinks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b["key"] == backlink["key"])
    );
    let agent = w
        .agent(
            "notes-backlinks",
            &["notes", "comments"],
            &[
                "notes:read",
                "comments:read",
                "comments:write",
                "links:read",
                "tasks:read",
                "threads:read",
            ],
            "direct",
            None,
        )
        .await;
    let comment = w
        .agent_call(
            &agent,
            "comments_create",
            json!({"subject":key,"body_md":"Agent discussion","idempotency_key":"agent-include"}),
        )
        .await;
    assert_eq!(ok_content(&comment)["status"], "applied");
    let body = w
        .agent_call(
            &agent,
            "notes_get",
            json!({"key":key,"include":["comments","backlinks"]}),
        )
        .await;
    let included = ok_content(&body);
    assert!(
        included["backlinks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|b| b["key"] != hidden["key"])
    );
    assert_eq!(included["comments"]["comments"][1]["author"]["ref"], "TH-1");
    assert!(included["comments"]["comments"][1]["author"]["on_behalf_of"]["name"].is_string());
    let body = w
        .call(
            "notes_get",
            json!({"key":key,"section":"Intro","include_block_ids":true}),
        )
        .await;
    let text = ok_content(&body)["body"]["text"].as_str().unwrap();
    assert!(text.contains("<!-- id:") && text.contains("alpha") && !text.contains("beta"));
    let section_id = ok_content(&body)["outline"][0]["id"].as_str().unwrap();
    let again = w
        .call("notes_get", json!({"key":key,"section":section_id}))
        .await;
    assert!(
        ok_content(&again)["body"]["text"]
            .as_str()
            .unwrap()
            .contains("alpha")
    );
}

#[tokio::test]
async fn escaped_long_content_with_comments_and_backlinks_reconstructs_exactly_under_budget() {
    let w = World::new().await;
    let space = w.space().await;
    let markdown = format!("```text\n{}\n```\n", "\"\\\t\u{0001}日本🦊\n".repeat(9000));
    let page = w.page(&space, "Fictional escaping", &markdown, None).await;
    let key = page["key"].as_str().unwrap();
    for i in 0..3 {
        w.call("comments_create",json!({"subject":key,"body_md":format!("Comment {i}: {}","\"\\\t日本".repeat(200)),"idempotency_key":format!("r6-{i}")})).await;
        w.page(
            &space,
            &format!("Fictional backlink {i}"),
            &format!("Read [[{key}]]"),
            None,
        )
        .await;
    }
    let expected: String =
        sqlx::query_scalar("SELECT markdown FROM notes.projection WHERE note_id=$1::uuid")
            .bind(page["id"].as_str().unwrap())
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    let mut cursor = Value::Null;
    let mut reconstructed = String::new();
    let mut windows = 0;
    loop {
        let body = w
            .call(
                "notes_get",
                json!({"key":key,"cursor":cursor,"include":["comments","backlinks"]}),
            )
            .await;
        let result = ok_content(&body);
        assert!(chars(result) <= BUDGET, "{}", chars(result));
        assert_eq!(result["comments"]["comments"].as_array().unwrap().len(), 3);
        assert_eq!(result["backlinks"].as_array().unwrap().len(), 3);
        reconstructed.push_str(result["body"]["text"].as_str().unwrap());
        windows += 1;
        assert!(windows < 100);
        cursor = result["next_cursor"].clone();
        if cursor.is_null() {
            assert_eq!(result["truncated"], false);
            break;
        }
        assert_eq!(result["truncated"], true);
    }
    assert!(windows > 3);
    assert_eq!(reconstructed, expected);
}

#[tokio::test]
async fn backlinks_are_not_silently_cut_at_a_graph_page_boundary() {
    let w = World::new().await;
    let space = w.space().await;
    let page = w.page(&space, "Fictional target", "Body", None).await;
    let key = page["key"].as_str().unwrap();
    let mut expected = Vec::new();
    for i in 0..51 {
        let source = w
            .page(
                &space,
                &format!("Fictional source {i}"),
                &format!("Read [[{key}]]"),
                None,
            )
            .await;
        expected.push(source["key"].as_str().unwrap().to_owned());
    }
    let body = w
        .call("notes_get", json!({"key":key,"include":["backlinks"]}))
        .await;
    let result = ok_content(&body);
    let mut actual: Vec<String> = result["backlinks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|link| link["key"].as_str().unwrap().to_owned())
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    assert!(chars(result) <= BUDGET);
}

#[tokio::test]
async fn list_spaces_tree_and_children_with_paging() {
    let w = World::new().await;
    let space = w.space().await;
    let parent = w.page(&space, "Parent", "Root", None).await;
    let key = parent["key"].as_str().unwrap();
    let child = w.page(&space, "Child", "Child", Some(key)).await;
    let body = w.call("notes_list", json!({})).await;
    assert!(
        ok_content(&body)["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["id"] == space && s["policy"].is_string())
    );
    let first = w
        .call("notes_list", json!({"space_id":space,"limit":1}))
        .await;
    let result = ok_content(&first);
    assert_eq!(keys(result), vec![key]);
    assert_eq!(result["items"][0]["has_children"], true);
    assert_eq!(result["truncated"], true);
    let next = w
        .call(
            "notes_list",
            json!({"space_id":space,"limit":1,"cursor":result["next_cursor"]}),
        )
        .await;
    assert_eq!(
        keys(ok_content(&next)),
        vec![child["key"].as_str().unwrap()]
    );
    let children = w.call("notes_list", json!({"parent":key})).await;
    assert_eq!(
        keys(ok_content(&children)),
        vec![child["key"].as_str().unwrap()]
    );
    assert_eq!(ok_content(&children)["items"][0]["parent"], key);
    assert_eq!(ok_content(&children)["items"][0]["has_children"], false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn min_version_after_a_rest_edit_reads_the_write() {
    let w = World::new().await;
    let (_http, tasks) = support::http_app_with_extensions(&w.t);
    let stop = tokio_util::sync::CancellationToken::new();
    let run = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        std::time::Duration::from_secs(5),
        tasks,
    ));
    let space = w.space().await;
    let page = w
        .page(&space, "Fictional read after write", "alpha", None)
        .await;
    let key = page["key"].as_str().unwrap();
    let mut edited = Value::Null;
    for _ in 0..80 {
        let (status, body) = w
            .rest_as(
                &w.token,
                "POST",
                &format!("/api/v1/notes/{key}:edit"),
                Some(json!({"ops":[{"op":"str_replace","old":"alpha","new":"gamma"}]})),
                &[("idempotency-key", "rest-edit")],
            )
            .await;
        if status == 503 {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        }
        assert_eq!(status, 200, "{body}");
        edited = body;
        break;
    }
    assert!(edited["doc_version"].is_number(), "{edited}");
    let a = w
        .agent("notes-min-version", &["notes"], SCOPES, "review", None)
        .await;
    let body = w
        .agent_call(
            &a,
            "notes_get",
            json!({"key":key,"min_version":edited["doc_version"]}),
        )
        .await;
    let result = ok_content(&body);
    assert!(result["doc_version"].as_i64().unwrap() >= edited["doc_version"].as_i64().unwrap());
    assert!(result["body"]["text"].as_str().unwrap().contains("gamma"));
    stop.cancel();
    run.await.unwrap().unwrap();
    let _ = TOM;
}

const WRITE_SCOPES: &[&str] = &[
    "notes:read",
    "notes:write",
    "tasks:read",
    "links:read",
    "review:read",
    "review:write",
    "threads:read",
];

fn assert_agent_actor(actor: &Value, agent: &mcp::AgentCreds) {
    assert_eq!(actor["type"], "agent");
    assert_eq!(actor["agent"]["kind"], "thread");
    assert_eq!(actor["agent"]["ref"], "TH-1");
    assert_eq!(actor["agent"]["grant_id"], json!(agent.grant_id));
    assert_eq!(actor["user_id"], json!(TOM));
}

#[tokio::test]
async fn attach_proposals_obey_grant_and_page_floors_and_apply_as_the_agent() {
    let w = World::new().await;
    let space = w.space().await;
    let target = w.task().await;
    for (grant, floor) in [("review", "direct"), ("direct", "review")] {
        let page = w
            .page(&space, "Fictional reviewed attachment", "Body", None)
            .await;
        w.rest(
            "PATCH",
            &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
            Some(json!({"agent_policy":floor})),
        )
        .await;
        let agent = w
            .agent(
                &format!("attach-{grant}-{floor}"),
                &["notes-write", "review"],
                WRITE_SCOPES,
                grant,
                None,
            )
            .await;
        let args = json!({"key":page["key"],"op":"attach","target":target["key"],"idempotency_key":format!("attach-{grant}-{floor}")});
        let response = w.agent_call(&agent, "notes_attach", args.clone()).await;
        let result = ok_content(&response);
        assert_eq!(result["status"], "proposed");
        let unchanged = w
            .rest(
                "GET",
                &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
                None,
            )
            .await;
        assert!(unchanged["attached"].as_array().unwrap().is_empty());
        approve(&w, result["proposal"].as_str().unwrap()).await;
        let changed = w
            .rest(
                "GET",
                &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
                None,
            )
            .await;
        assert_eq!(changed["attached"][0]["ref"], target["key"]);
        assert_agent_actor(&changed["updated_by"]["via"], &agent);
        assert_eq!(
            ok_content(&w.agent_call(&agent, "notes_attach", args).await),
            result
        );
    }
    let agent = w
        .agent(
            "attach-read-only",
            &["notes-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let page = w
        .page(&space, "Fictional protected page", "Body", None)
        .await;
    w.rest(
        "PATCH",
        &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
        Some(json!({"agent_policy":"read_only"})),
    )
    .await;
    assert_eq!(error_code(&w.agent_call(&agent, "notes_attach", json!({"key":page["key"],"op":"attach","target":target["key"],"idempotency_key":"attach-denied"})).await), "forbidden");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn revert_edit_policies_source_floor_replay_and_attribution() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let space = w.space().await;
    let editor = w
        .agent(
            "undo-editor",
            &["notes-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    for (mode, expected) in [
        ("direct", "applied"),
        ("review", "applied"),
        ("direct_above", "applied"),
        ("record_only", "recorded"),
        ("deny", "forbidden"),
    ] {
        let page = w.page(&space, "Fictional undo page", "alpha", None).await;
        let edited = w.agent_call(&editor, "notes_edit", json!({"key":page["key"],"ops":[{"op":"str_replace","old":"alpha","new":"gamma"}],"idempotency_key":format!("undo-edit-{mode}")})).await;
        let edit = ok_content(&edited)["agent_edit_id"].clone();
        let agent = w
            .agent(
                &format!("undo-{mode}"),
                &["notes-write"],
                WRITE_SCOPES,
                mode,
                None,
            )
            .await;
        let args = json!({"agent_edit_id":edit,"idempotency_key":format!("undo-{mode}")});
        let response = w
            .agent_call(&agent, "notes_revert_edit", args.clone())
            .await;
        if expected == "forbidden" {
            assert_eq!(error_code(&response), expected);
        } else {
            assert_eq!(ok_content(&response)["status"], expected);
            assert_eq!(
                ok_content(
                    &w.agent_call(&agent, "notes_revert_edit", args.clone())
                        .await
                ),
                ok_content(&response)
            );
            let mut changed = args.clone();
            changed["reason"] = json!("A different request");
            assert_eq!(
                error_code(&w.agent_call(&agent, "notes_revert_edit", changed).await),
                "idempotency_key_reused"
            );
            if expected == "applied" {
                let mut again = args;
                again["idempotency_key"] = json!(format!("undo-again-{mode}"));
                assert_eq!(
                    ok_content(&w.agent_call(&agent, "notes_revert_edit", again).await)["already_reverted"],
                    true
                );
                let actor: Value = sqlx::query_scalar("SELECT actor FROM events.outbox WHERE subject_ref=$1 AND type='notes.edit.reverted'")
                    .bind(page["key"].as_str().unwrap()).fetch_one(w.t.test.admin()).await.unwrap();
                assert_agent_actor(&actor, &agent);
            }
        }
        let reverted: bool = sqlx::query_scalar(
            "SELECT reverted_at IS NOT NULL FROM notes.agent_edit WHERE id=$1::uuid",
        )
        .bind(edit.as_str().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert_eq!(reverted, expected == "applied");
        let body = w.call("notes_get", json!({"key":page["key"]})).await;
        assert_eq!(
            ok_content(&body)["body"]["text"]
                .as_str()
                .unwrap()
                .contains("gamma"),
            expected != "applied"
        );
    }
    let page = w
        .page(&space, "Fictional source checks", "alpha", None)
        .await;
    let edited = w.agent_call(&editor, "notes_edit", json!({"key":page["key"],"ops":[{"op":"str_replace","old":"alpha","new":"gamma"}],"idempotency_key":"source-edit"})).await;
    let edit = ok_content(&edited)["agent_edit_id"].clone();
    sqlx::query("INSERT INTO graph.entity(id,prefix,number,module,entity_type,title,visibility) VALUES($1,'TH',2,'threads','thread','Fictional other thread','org')")
        .bind(uuid::Uuid::now_v7()).execute(w.t.test.admin()).await.unwrap();
    let other = mcp::agent_with_subject(
        &w.t,
        TOM,
        "other-source",
        "TH-2",
        mcp::AgentProfile {
            toolsets: &["notes-write"],
            scopes: WRITE_SCOPES,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":"direct"}}),
        },
    )
    .await;
    assert_eq!(
        error_code(
            &w.agent_call(
                &other,
                "notes_revert_edit",
                json!({"agent_edit_id":edit,"idempotency_key":"foreign-undo"})
            )
            .await
        ),
        "forbidden"
    );
    w.rest(
        "PATCH",
        &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
        Some(json!({"agent_policy":"read_only"})),
    )
    .await;
    assert_eq!(
        error_code(
            &w.agent_call(
                &editor,
                "notes_revert_edit",
                json!({"agent_edit_id":edit,"idempotency_key":"readonly-undo"})
            )
            .await
        ),
        "forbidden"
    );
    let audits = mcp::audit_rows(&w.t).await;
    for expected in ["applied", "recorded"] {
        assert!(
            audits.iter().any(
                |a| a.details["tool"] == "notes.revert_edit" && a.details["result"] == expected
            )
        );
    }
    stop.cancel();
    run.await.unwrap().unwrap();
}

struct PendingGate;

#[async_trait::async_trait]
impl wrapt_notes::EditGate for PendingGate {
    async fn gate(
        &self,
        _: &wrapt_core::Ctx,
        _: wrapt_shell_api::ProposalDraft,
    ) -> Result<wrapt_shell_api::GateOutcome, wrapt_shell_api::ShellError> {
        Ok(wrapt_shell_api::GateOutcome::Pending(
            "PC-9".parse().unwrap(),
        ))
    }
}

struct UnusedFiles;
impl wrapt_notes::FilesEraser for UnusedFiles {
    fn erase_owners<'a>(
        &'a self,
        _: &'a [uuid::Uuid],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_notes::FilesErasure, wrapt_notes::FilesEraseError>,
    > {
        Box::pin(async { panic!("edit does not erase files") })
    }
}

#[tokio::test]
async fn pending_edit_gate_returns_a_proposal_with_settling() {
    use std::sync::Arc;
    use wrapt_core::{
        actor::{Actor, AgentInfo, AgentKind},
        id::GrantId,
        principal::{
            AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
        },
    };
    let w = World::new().await;
    let space = w.space().await;
    let page = w
        .page(&space, "Fictional pending edit", "alpha", None)
        .await;
    let gate = wrapt_notes::LateGate::new();
    gate.set(Arc::new(PendingGate));
    let p = &w.t.app.platform;
    let late = wrapt_notes::LateNotesTools::new();
    late.set(
        wrapt_notes::NotesDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            people: Arc::new(p.identity.clone()),
            settings: p.settings.clone(),
            clock: w.t.clock.clone(),
            authenticator: Arc::new(p.identity.clone()),
            recheck: p.user_recheck.clone(),
            realtime: wrapt_realtime::RealtimeConfig::default(),
            files_eraser: Arc::new(UnusedFiles),
            jobs: p.late_jobs.clone(),
            gate,
            directory: Arc::new(p.projects.clone()),
            probe: Arc::new(wrapt_plugins_api::AlwaysOn),
        },
        Arc::new(wrapt_search::Search::new(wrapt_search::SearchDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            projects: None,
        })),
    );
    let agent = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".into(),
    };
    let principal = Principal::new(TOM, Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            agent.grant_id,
            agent.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Review)),
    );
    let cx = wrapt_core::Ctx::builder(
        Actor::Agent {
            user_id: TOM,
            agent,
        },
        principal,
        w.t.clock.clone(),
    )
    .build()
    .unwrap();
    let tool = wrapt_notes::mcp_tools(late)
        .into_iter()
        .find(|t| t.name == "notes.edit")
        .unwrap();
    let output = (tool.handler)(wrapt_mcp_api::ToolCall {cx,args:json!({"key":page["key"],"ops":[{"op":"append","markdown":"Pending"}],"idempotency_key":"fake-pending"})}).await.unwrap();
    assert_eq!(
        output.value,
        json!({"status":"proposed","proposal":"PC-9","review_url":"/review/PC-9","settling":true})
    );
    assert_eq!(output.outcome, wrapt_mcp_api::Outcome::Proposed);
}

#[tokio::test]
async fn create_attach_replay_and_changed_body_reuse() {
    let w = World::new().await;
    let space = w.space().await;
    let task = w.task().await;
    let a = w
        .agent(
            "notes-writer",
            &["notes", "notes-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let args = json!({"space_id":space,"title":"Fictional agent page","markdown":"Initial text","attach_to":[task["key"]],"idempotency_key":"create-once"});
    let body = w.agent_call(&a, "notes_create", args.clone()).await;
    let result = ok_content(&body);
    assert_eq!(result["status"], "applied");
    let key = result["ref"].as_str().unwrap();
    let page = w.rest("GET", &format!("/api/v1/notes/{key}"), None).await;
    assert_eq!(page["owner_id"], json!(TOM));
    assert_eq!(page["created_by_agent"], true);
    assert_eq!(page["created_by"]["via"]["type"], "agent");
    assert_eq!(page["attached"][0]["ref"], task["key"]);
    assert_agent_actor(&page["created_by"]["via"], &a);
    let actors: Vec<Value> = sqlx::query_scalar("SELECT actor FROM events.outbox WHERE subject_ref=$1 AND type IN ('notes.note.created','notes.note.attached')")
        .bind(key).fetch_all(w.t.test.admin()).await.unwrap();
    assert_eq!(actors.len(), 2);
    for actor in actors {
        assert_agent_actor(&actor, &a);
    }
    let replay = w.agent_call(&a, "notes_create", args.clone()).await;
    assert_eq!(ok_content(&replay), result);
    let mut changed = args;
    changed["title"] = json!("Changed");
    assert_eq!(
        error_code(&w.agent_call(&a, "notes_create", changed).await),
        "idempotency_key_reused"
    );
    let target = w.page(&space, "Fictional target", "Target", None).await;
    let attach =
        json!({"key":key,"op":"attach","target":target["key"],"idempotency_key":"attach-once"});
    let first = w.agent_call(&a, "notes_attach", attach.clone()).await;
    assert_eq!(ok_content(&first)["status"], "applied");
    let attached = w.rest("GET", &format!("/api/v1/notes/{key}"), None).await;
    assert_agent_actor(&attached["updated_by"]["via"], &a);
    let actor: Value = sqlx::query_scalar("SELECT actor FROM events.outbox WHERE subject_ref=$1 AND type='notes.note.attached' ORDER BY occurred_at DESC,id DESC LIMIT 1")
        .bind(key).fetch_one(w.t.test.admin()).await.unwrap();
    assert_agent_actor(&actor, &a);
    let mut detach = attach.clone();
    detach["op"] = json!("detach");
    detach["idempotency_key"] = json!("detach-once");
    assert_eq!(
        ok_content(&w.agent_call(&a, "notes_attach", detach).await)["status"],
        "applied"
    );
    assert_eq!(
        ok_content(&w.agent_call(&a, "notes_attach", attach.clone()).await),
        ok_content(&first)
    );
    let after = w.rest("GET", &format!("/api/v1/notes/{key}"), None).await;
    assert!(
        !after["attached"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ref"] == target["key"])
    );
    let mut changed = attach;
    changed["op"] = json!("detach");
    assert_eq!(
        error_code(&w.agent_call(&a, "notes_attach", changed).await),
        "idempotency_key_reused"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pat_edit_append_replays_once_and_rejects_changed_body() {
    let w = World::new().await;
    let (_http, tasks) = support::http_app_with_extensions(&w.t);
    let stop = tokio_util::sync::CancellationToken::new();
    let run = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        std::time::Duration::from_secs(5),
        tasks,
    ));
    let space = w.space().await;
    let page = w.page(&space, "Fictional retries", "Initial", None).await;
    let args = json!({"key":page["key"],"ops":[{"op":"append","markdown":"\n\nOnce only"}],"idempotency_key":"pat-edit"});
    let mut first = Value::Null;
    for _ in 0..80 {
        let body = w.call("notes_edit", args.clone()).await;
        if body["result"]["isError"] == true && error_code(&body) == "service_unavailable" {
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            continue;
        }
        first = ok_content(&body).clone();
        break;
    }
    assert_eq!(first["status"], "applied");
    assert_eq!(first["changed_markdown"]["trust"], "untrusted");
    assert_eq!(first["changed_markdown"]["source"], page["key"]);
    assert_eq!(
        ok_content(&w.call("notes_edit", args.clone()).await),
        &first
    );
    let mut changed = args;
    changed["ops"][0]["markdown"] = json!("Different");
    assert_eq!(
        error_code(&w.call("notes_edit", changed).await),
        "idempotency_key_reused"
    );
    let body = w
        .call(
            "notes_get",
            json!({"key":page["key"],"min_version":first["version"]}),
        )
        .await;
    assert_eq!(
        ok_content(&body)["body"]["text"]
            .as_str()
            .unwrap()
            .matches("Once only")
            .count(),
        1
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}

async fn approve(w: &World, key: &str) -> Value {
    let current = w
        .rest("GET", &format!("/api/v1/review/proposals/{key}"), None)
        .await;
    let etag = format!("\"{}\"", current["version"]);
    let (status, body) = w
        .rest_as(
            &w.token,
            "POST",
            &format!("/api/v1/review/proposals/{key}:approve"),
            Some(json!({})),
            &[("if-match", &etag)],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "applied", "{body}");
    body
}
async fn runtime(
    w: &World,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<Result<(), wrapt_app::supervise::SuperviseError>>,
) {
    let (_http, tasks) = support::http_app_with_extensions(&w.t);
    let stop = tokio_util::sync::CancellationToken::new();
    let run = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        std::time::Duration::from_secs(5),
        tasks,
    ));
    for _ in 0..200 {
        let ready: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM notes.collab_leader)")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
        if ready {
            return (stop, run);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("Notes leader did not start");
}

/// Creation had the same route split as edits; attachment shares the generic tool path.
async fn creation_and_attachment_policy_replays(
    w: &World,
    first_actor: &mcp::AgentCreds,
    retry_actor: &mcp::AgentCreds,
    proposed: bool,
) {
    let space = w.space().await;
    let page = w
        .page(&space, "Fictional attachment page", "Body", None)
        .await;
    let target = w
        .page(&space, "Fictional attachment target", "Body", None)
        .await;
    for (tool, args) in [
        (
            "notes_create",
            json!({"space_id":space,"title":"Fictional replay creation","idempotency_key":"creation-policy-replay"}),
        ),
        (
            "notes_attach",
            json!({"key":page["key"],"op":"attach","target":target["key"],"idempotency_key":"attachment-policy-replay"}),
        ),
    ] {
        let before: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
        let first = w.agent_call(first_actor, tool, args.clone()).await;
        assert_eq!(
            ok_content(&first)["status"],
            if proposed { "proposed" } else { "applied" }
        );
        if tool == "notes_attach" && !proposed {
            w.call("notes_attach", json!({"key":page["key"],"op":"detach","target":target["key"],"idempotency_key":"detach-before-policy-retry"})).await;
        }
        let replay = w.agent_call(retry_actor, tool, args.clone()).await;
        assert_eq!(ok_content(&replay), ok_content(&first));
        let after: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.proposal")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
        assert_eq!(after - before, i64::from(proposed));
        if tool == "notes_attach" {
            let current = w
                .rest(
                    "GET",
                    &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
                    None,
                )
                .await;
            assert!(current["attached"].as_array().unwrap().is_empty());
        } else {
            let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE space_id=$1::uuid AND title='Fictional replay creation'")
                .bind(&space).fetch_one(w.t.test.admin()).await.unwrap();
            assert_eq!(count, i64::from(!proposed));
        }
        if proposed {
            approve(w, ok_content(&first)["proposal"].as_str().unwrap()).await;
            assert_eq!(
                ok_content(&w.agent_call(retry_actor, tool, args.clone()).await),
                ok_content(&first)
            );
            if tool == "notes_create" {
                let count: i64 = sqlx::query_scalar("SELECT count(*) FROM notes.note WHERE space_id=$1::uuid AND title='Fictional replay creation'")
                    .bind(&space).fetch_one(w.t.test.admin()).await.unwrap();
                assert_eq!(count, 1);
            } else {
                let current = w
                    .rest(
                        "GET",
                        &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
                        None,
                    )
                    .await;
                assert_eq!(current["attached"].as_array().unwrap().len(), 1);
            }
        }
        let mut changed = args.clone();
        changed["reason"] = json!("Another request");
        assert_eq!(
            error_code(&w.agent_call(retry_actor, tool, changed).await),
            "idempotency_key_reused"
        );
        // A narrower grant for the same actor must not replay a result outside its access.
        let limited = w
            .agent(
                &format!("narrow-replay-{tool}"),
                &["notes-write", "review"],
                WRITE_SCOPES,
                "direct",
                Some(ResourceLimit::new([LimitedEntity {
                    id: target["id"].as_str().unwrap().parse().unwrap(),
                    module: "notes".into(),
                    reference: target["key"].as_str().unwrap().parse().unwrap(),
                }])),
            )
            .await;
        assert_eq!(
            error_code(&w.agent_call(&limited, tool, args).await),
            "not_found"
        );
    }
}

#[tokio::test]
async fn a_read_only_reader_reads_a_creation_proposal_diff() {
    let w = World::new().await;
    let space = w
        .rest(
            "POST",
            "/api/v1/notes/spaces",
            Some(json!({
                "name":"Fictional review destination", "kind":"restricted"
            })),
        )
        .await;
    let members = format!(
        "/api/v1/notes/spaces/{}/members",
        space["id"].as_str().unwrap()
    );
    w.rest(
        "POST",
        &members,
        Some(json!({"user_id":TOM,"role":"editor"})),
    )
    .await;
    let parent = w
        .page(
            space["id"].as_str().unwrap(),
            "Fictional parent",
            "Parent body",
            None,
        )
        .await;
    let proposer = w
        .agent(
            "creation-author",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "review",
            None,
        )
        .await;
    let reader = w
        .agent(
            "creation-reader",
            &["notes", "review"],
            &["notes:read", "review:read"],
            "review",
            None,
        )
        .await;
    let mut proposals = Vec::new();
    for parent_key in [Value::Null, parent["key"].clone()] {
        let mut args = json!({
            "title":"Fictional proposed page",
            "markdown":"Proposed body", "idempotency_key":format!("read-diff-{parent_key}")
        });
        if parent_key.is_null() {
            args["space_id"] = space["id"].clone();
        } else {
            args["parent"] = parent_key;
        }
        let response = w.agent_call(&proposer, "notes_create", args).await;
        proposals.push(ok_content(&response)["proposal"].clone());
    }
    // Attach diffs use the same read contract and already have a separate read path.
    let target = w
        .page(
            space["id"].as_str().unwrap(),
            "Fictional attachment",
            "Target body",
            None,
        )
        .await;
    let response = w.agent_call(&proposer, "notes_attach", json!({
        "key":parent["key"], "op":"attach", "target":target["key"], "idempotency_key":"read-attach-diff"
    })).await;
    proposals.push(ok_content(&response)["proposal"].clone());
    w.rest(
        "PATCH",
        &format!("{members}/{TOM}"),
        Some(json!({"role":"viewer"})),
    )
    .await;
    for proposal in &proposals {
        let response = w
            .agent_call(&reader, "review_get", json!({"proposal":proposal}))
            .await;
        let result = ok_content(&response);
        assert!(result["diff"].is_object(), "{result}");
        assert!(
            result
                .to_string()
                .contains(if proposal == proposals.last().unwrap() {
                    "Attached to"
                } else {
                    "Proposed body"
                }),
            "{result}"
        );
    }
    w.rest("DELETE", &format!("{members}/{TOM}"), None).await;
    for proposal in proposals {
        let response = w
            .agent_call(&reader, "review_get", json!({"proposal":proposal}))
            .await;
        assert_eq!(error_code(&response), "not_found", "{response}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_retry_after_policy_turns_gated_replays_the_applied_result() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let space = w.space().await;
    let page = w
        .page(&space, "Fictional replay page", "Initial body", None)
        .await;
    let direct = w
        .agent(
            "edit-before-review",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let args = json!({"key":page["key"],"ops":[{"op":"append","markdown":"Unique addition"}],"idempotency_key":"policy-replay"});
    let first = w.agent_call(&direct, "notes_edit", args.clone()).await;
    assert_eq!(ok_content(&first)["status"], "applied");
    // The new credential keeps the same source and accountable person, with a review policy.
    let review = w
        .agent(
            "edit-after-review",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "review",
            None,
        )
        .await;
    let replay = w.agent_call(&review, "notes_edit", args.clone()).await;
    assert_eq!(ok_content(&replay), ok_content(&first));
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.proposal WHERE kind='notes.edit'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 0);
    let body = w.call("notes_get", json!({"key":page["key"]})).await;
    assert_eq!(
        ok_content(&body)["body"]["text"]
            .as_str()
            .unwrap()
            .matches("Unique addition")
            .count(),
        1
    );
    let mut changed = args;
    changed["ops"][0]["markdown"] = json!("Different addition");
    assert_eq!(
        error_code(&w.agent_call(&review, "notes_edit", changed).await),
        "idempotency_key_reused"
    );
    creation_and_attachment_policy_replays(&w, &direct, &review, false).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_retry_after_policy_turns_direct_replays_the_proposal() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let space = w.space().await;
    let page = w
        .page(&space, "Fictional replay page", "Initial body", None)
        .await;
    let review = w
        .agent(
            "edit-before-direct",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "review",
            None,
        )
        .await;
    let args = json!({"key":page["key"],"ops":[{"op":"append","markdown":"Unique addition"}],"idempotency_key":"policy-replay"});
    let first = w.agent_call(&review, "notes_edit", args.clone()).await;
    assert_eq!(ok_content(&first)["status"], "proposed");
    let direct = w
        .agent(
            "edit-after-direct",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let replay = w.agent_call(&direct, "notes_edit", args).await;
    assert_eq!(ok_content(&replay), ok_content(&first));
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM notes.agent_edit WHERE note_id=$1::uuid")
            .bind(page["id"].as_str().unwrap())
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 0);
    approve(&w, ok_content(&first)["proposal"].as_str().unwrap()).await;
    let body = w.call("notes_get", json!({"key":page["key"]})).await;
    assert_eq!(
        ok_content(&body)["body"]["text"]
            .as_str()
            .unwrap()
            .matches("Unique addition")
            .count(),
        1
    );
    creation_and_attachment_policy_replays(&w, &review, &direct, true).await;
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn create_destination_and_grant_floors_and_approval_keep_agent_ownership() {
    let w = World::new().await;
    for (grant, floor) in [("direct", "review"), ("review", "direct")] {
        let space=w.rest("POST","/api/v1/notes/spaces",Some(json!({"name":"Fictional reviewed destination","kind":"workspace","default_agent_policy":floor}))).await;
        let a = w
            .agent(
                &format!("create-{grant}-{floor}"),
                &["notes-write", "review"],
                WRITE_SCOPES,
                grant,
                None,
            )
            .await;
        let args = json!({"space_id":space["id"],"title":"Fictional proposed page","markdown":"Agent body","idempotency_key":format!("create-{grant}-{floor}")});
        let first = w.agent_call(&a, "notes_create", args.clone()).await;
        let proposed = ok_content(&first);
        assert_eq!(proposed["status"], "proposed");
        assert_eq!(
            ok_content(&w.agent_call(&a, "notes_create", args.clone()).await),
            proposed
        );
        let key = proposed["proposal"].as_str().unwrap();
        approve(&w, key).await;
        let created: Value =
            sqlx::query_scalar("SELECT to_jsonb(n) FROM notes.note n WHERE space_id=$1::uuid")
                .bind(space["id"].as_str().unwrap())
                .fetch_one(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(created["owner_id"], json!(TOM));
        assert_eq!(created["created_by"], json!(TOM));
        assert_eq!(created["created_via"]["type"], "agent");
        assert_eq!(created["created_via"]["agent"]["ref"], "TH-1");
        assert_eq!(
            created["created_via"]["agent"]["grant_id"],
            json!(a.grant_id)
        );
        let mut changed = args;
        changed["title"] = json!("Changed");
        assert_eq!(
            error_code(&w.agent_call(&a, "notes_create", changed).await),
            "idempotency_key_reused"
        );
    }
    let space=w.rest("POST","/api/v1/notes/spaces",Some(json!({"name":"Fictional read only destination","kind":"workspace","default_agent_policy":"read_only"}))).await;
    let a = w
        .agent(
            "create-read-only",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    assert_eq!(
        error_code(
            &w.agent_call(
                &a,
                "notes_create",
                json!({"space_id":space["id"],"title":"Forbidden","idempotency_key":"readonly"})
            )
            .await
        ),
        "forbidden"
    );
    let direct = w.space().await;
    let parent = w.page(&direct, "Fictional parent", "Parent", None).await;
    let child=w.agent_call(&a,"notes_create",json!({"parent":parent["key"],"title":"Fictional child","idempotency_key":"parent-create"})).await;
    assert_eq!(ok_content(&child)["status"], "applied");
}

#[tokio::test]
async fn creation_proposals_submitted_over_rest_take_private_or_restricted_destination_acl() {
    let w = World::new().await;
    let other = mcp::pat(&w.t, TOM).await;
    let spaces = w.rest("GET", "/api/v1/notes/spaces", None).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .clone();
    let restricted = w
        .rest(
            "POST",
            "/api/v1/notes/spaces",
            Some(json!({"name":"Fictional restricted destination","kind":"restricted"})),
        )
        .await["id"]
        .clone();
    for space in [&private, &restricted] {
        for omitted in [true, false] {
            let mut args = json!({"kind":"notes.create","payload":{"space_id":space,"title":"Fictional private proposal","attach_to":[]},"reviewers":[MAYA,TOM],"idempotency_key":format!("acl-{space}-{omitted}")});
            if !omitted {
                args["acl"] = json!({"visibility":"org","acl_principals":[],"data_class":null});
            }
            let body = w.rest("POST", "/api/v1/review/proposals", Some(args)).await;
            let key = body["key"].as_str().unwrap();
            let row: Value =
                sqlx::query_scalar("SELECT to_jsonb(p) FROM shell.proposal p WHERE number=$1")
                    .bind(key.trim_start_matches("PC-").parse::<i64>().unwrap())
                    .fetch_one(w.t.test.admin())
                    .await
                    .unwrap();
            assert_eq!(row["visibility"], "restricted");
            assert_eq!(
                row["acl_principals"],
                if space == &private {
                    json!([MAYA])
                } else {
                    json!([space])
                }
            );
            let (status, _) = w
                .rest_as(
                    &other,
                    "GET",
                    &format!("/api/v1/review/proposals/{key}"),
                    None,
                    &[],
                )
                .await;
            assert_eq!(status, 404);
            let (_, list) = w
                .rest_as(&other, "GET", "/api/v1/review/proposals", None, &[])
                .await;
            assert!(
                !list["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|p| p["key"] == key)
            );
            let recipients:Vec<uuid::Uuid>=sqlx::query_scalar("SELECT recipient_id FROM shell.inbox_item WHERE type_id='review.request' AND source_ref=$1").bind(key).fetch_all(w.t.test.admin()).await.unwrap();
            assert!(!recipients.contains(&TOM.as_uuid()));
            assert!(recipients.contains(&MAYA.as_uuid()));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edit_policy_outcomes_attribution_replay_rate_limit_and_agent_undo() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let space = w.space().await;
    for (mode, confidence, status) in [
        ("direct", 0.8, "applied"),
        ("review", 0.8, "proposed"),
        ("direct_above", 0.9, "applied"),
        ("direct_above", 0.1, "proposed"),
        ("record_only", 0.8, "recorded"),
    ] {
        let a = w
            .agent(
                &format!("edit-{mode}-{confidence}"),
                &["notes-write", "review"],
                WRITE_SCOPES,
                mode,
                None,
            )
            .await;
        let page = w.page(&space, "Fictional policy page", "alpha", None).await;
        let args = json!({"key":page["key"],"ops":[{"op":"str_replace","old":"alpha","new":"gamma"}],"confidence":confidence,"idempotency_key":format!("edit-{mode}-{confidence}")});
        let body = w.agent_call(&a, "notes_edit", args.clone()).await;
        let result = ok_content(&body);
        assert_eq!(result["status"], status, "{body}");
        assert_eq!(
            ok_content(&w.agent_call(&a, "notes_edit", args.clone()).await),
            result
        );
        if status == "applied" {
            assert!(
                result["agent_edit_id"].is_string()
                    && result["version"].as_i64().unwrap() > page["doc_version"].as_i64().unwrap()
            );
            assert_eq!(result["changed_markdown"]["trust"], "untrusted");
            assert_eq!(result["changed_markdown"]["source"], page["key"]);
            assert!(
                result["changed_markdown"]["text"]
                    .as_str()
                    .unwrap()
                    .contains("gamma")
            );
            let actor: Value =
                sqlx::query_scalar("SELECT actor FROM notes.agent_edit WHERE id=$1::uuid")
                    .bind(result["agent_edit_id"].as_str().unwrap())
                    .fetch_one(w.t.test.admin())
                    .await
                    .unwrap();
            assert_agent_actor(&actor, &a);
            let actor: Value = sqlx::query_scalar(
                "SELECT actor FROM events.outbox WHERE subject_ref=$1 AND type='notes.note.edited'",
            )
            .bind(page["key"].as_str().unwrap())
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
            assert_agent_actor(&actor, &a);
            if mode == "direct_above" {
                assert!(result["proposal"].is_string());
            }
        } else if status == "proposed" {
            approve(&w, result["proposal"].as_str().unwrap()).await;
        }
        let mut changed = args;
        changed["ops"][0]["new"] = json!("different");
        assert_eq!(
            error_code(&w.agent_call(&a, "notes_edit", changed).await),
            "idempotency_key_reused"
        );
    }
    // Page policy holds back a direct grant, even when confidence is high.
    let a = w
        .agent(
            "edit-floor",
            &["notes-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let page = w.page(&space, "Fictional review page", "alpha", None).await;
    w.rest(
        "PATCH",
        &format!("/api/v1/notes/{}", page["key"].as_str().unwrap()),
        Some(json!({"agent_policy":"review"})),
    )
    .await;
    let body=w.agent_call(&a,"notes_edit",json!({"key":page["key"],"ops":[{"op":"append","markdown":"Addition"}],"idempotency_key":"page-floor"})).await;
    assert_eq!(ok_content(&body)["status"], "proposed");
    // The limit is shared by source across all pages and grants.
    let operations=sqlx::query_scalar::<_,i64>("SELECT COALESCE(sum(jsonb_array_length(ops)),0)::bigint FROM notes.agent_edit WHERE source_ref='TH-1' AND COALESCE(summary->>'human_approved','false') <> 'true'").fetch_one(w.t.test.admin()).await.unwrap();
    let page = w.page(&space, "Fictional limit", "alpha", None).await;
    for n in operations..30 {
        let out=w.agent_call(&a,"notes_edit",json!({"key":page["key"],"ops":[{"op":"append","markdown":"More"}],"idempotency_key":format!("limit-{n}")})).await;
        assert_eq!(ok_content(&out)["status"], "applied");
    }
    let limited = w.agent_call(&a,"notes_edit",json!({"key":page["key"],"ops":[{"op":"append","markdown":"Too much"}],"idempotency_key":"over-limit"})).await;
    assert_eq!(error_code(&limited), "rate_limited");
    let problem: Value =
        serde_json::from_str(limited["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(problem["retryable"], true);
    assert!(problem["hint"].as_str().unwrap().contains("retry"));
    stop.cancel();
    run.await.unwrap().unwrap();
}

// ---- projects (ADR-0112, PJ3 T7) ---------------------------------------------------------------

/// Isolation on, projects `alpha` and `beta`, Tom a member of alpha only, Maya the admin; a
/// workspace space and a page in each (made by the admin). Returns the ids of the projects and
/// the two spaces.
struct Two {
    alpha: uuid::Uuid,
    beta: uuid::Uuid,
    space_a: String,
    space_b: String,
}

async fn two_projects(w: &World) -> Two {
    use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
    let platform = &w.t.app.platform;
    let system = wrapt_core::Ctx::system("test", w.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = w.cx();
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
    platform
        .projects
        .add_member(&admin, ids[0], TOM, ProjectRole::Member)
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    let mut spaces = Vec::new();
    for (name, project) in [("Alpha space", "alpha"), ("Beta space", "beta")] {
        let made = w
            .rest(
                "POST",
                "/api/v1/notes/spaces",
                Some(json!({"name":name,"kind":"workspace","project":project})),
            )
            .await;
        spaces.push(made["id"].as_str().unwrap().to_owned());
    }
    w.page(&spaces[0], "Alpha roadmap", "quokka alpha", None)
        .await;
    w.page(&spaces[1], "Beta roadmap", "quokka beta", None)
        .await;
    w.drain().await;
    Two {
        alpha: ids[0].as_uuid(),
        beta: ids[1].as_uuid(),
        space_a: spaces[0].clone(),
        space_b: spaces[1].clone(),
    }
}

async fn bound_agent(w: &World, sandbox: &str, project: uuid::Uuid) -> mcp::AgentCreds {
    let scopes = [SCOPES, &["notes:write", "review:read", "review:write"]].concat();
    mcp::agent_with_project(
        &w.t,
        MAYA,
        sandbox,
        "TH-1",
        mcp::AgentProfile {
            toolsets: &["notes", "notes-write"],
            scopes: &scopes,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":"direct"}}),
        },
        Some(project),
    )
    .await
}

#[tokio::test]
async fn notes_tools_declare_project_and_a_bound_grant_gets_its_project_filled() {
    let w = World::new().await;
    let two = two_projects(&w).await;
    let agent = bound_agent(&w, "bound-alpha", two.alpha).await;

    // the schemas declare `project` (optional) on search, list and create
    let body = w.agent_request(&agent, "tools/list", None, json!({})).await;
    for name in ["notes_search", "notes_list", "notes_create"] {
        let tool = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("{name} listed"));
        let schema = &tool["inputSchema"];
        assert!(
            schema["properties"]["project"].is_object(),
            "{name}: {schema}"
        );
        assert!(
            !schema["required"]
                .as_array()
                .is_some_and(|r| r.iter().any(|f| f == "project")),
            "{name}: project is optional"
        );
    }

    // list: spaces of the grant's project only, though Maya (admin) reaches both
    let listed = w.agent_call(&agent, "notes_list", json!({})).await;
    let names: Vec<String> = ok_content(&listed)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(names.contains(&"Alpha space".to_owned()), "{names:?}");
    assert!(!names.contains(&"Beta space".to_owned()), "{names:?}");
    // search: the grant's project is filled in
    let found = w
        .agent_call(&agent, "notes_search", json!({"query":"quokka"}))
        .await;
    let titles: Vec<String> = ok_content(&found)["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(titles, vec!["Alpha roadmap".to_owned()], "{found}");
    // naming the same project passes, another is refused
    let same = w
        .agent_call(
            &agent,
            "notes_search",
            json!({"query":"quokka","project":"alpha"}),
        )
        .await;
    assert_eq!(ok_content(&same)["items"].as_array().unwrap().len(), 1);
    for (tool, args) in [
        ("notes_search", json!({"query":"quokka","project":"beta"})),
        ("notes_list", json!({"project":"beta"})),
        (
            "notes_create",
            json!({"space_id":two.space_a,"title":"Elsewhere","project":"beta","idempotency_key":"k-bound-0"}),
        ),
    ] {
        let refused = w.agent_call(&agent, tool, args).await;
        assert_eq!(error_code(&refused), "forbidden", "{tool}: {refused}");
        assert!(
            refused.to_string().contains("project.mismatch"),
            "{tool}: {refused}"
        );
    }
    // create: lands in the space's project, which is the grant's
    let made = w
        .agent_call(
            &agent,
            "notes_create",
            json!({"space_id":two.space_a,"title":"By a bound agent","idempotency_key":"k-bound-1"}),
        )
        .await;
    assert_eq!(ok_content(&made)["status"], "applied", "{made}");
    let key = ok_content(&made)["ref"].as_str().unwrap();
    let project: Option<uuid::Uuid> =
        sqlx::query_scalar("SELECT project_id FROM notes.note WHERE number = $1")
            .bind(key.trim_start_matches("N-").parse::<i64>().unwrap())
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(project, Some(two.alpha));
    // a space of another project than the grant's is not reachable
    let other = w
        .agent_call(
            &agent,
            "notes_create",
            json!({"space_id":two.space_b,"title":"Sneaky","idempotency_key":"k-bound-2"}),
        )
        .await;
    assert_eq!(other["result"]["isError"], true, "{other}");
}

#[tokio::test]
async fn tools_list_hides_notes_when_the_module_is_off_in_the_grants_project() {
    use wrapt_projects_api::{ProjectId, ProjectsService};
    let w = World::new().await;
    let two = two_projects(&w).await;
    let in_alpha = bound_agent(&w, "off-alpha", two.alpha).await;
    let names = |body: &Value| -> Vec<String> { tool_names(body) };
    let body = w
        .agent_request(&in_alpha, "tools/list", None, json!({}))
        .await;
    assert!(names(&body).contains(&"notes_search".to_owned()));
    w.t.app
        .platform
        .projects
        .set_module(&w.cx(), ProjectId::from_uuid(two.alpha), "notes", false)
        .await
        .unwrap();
    w.t.app.platform.identity.evict_cached_all();
    let body = w
        .agent_request(&in_alpha, "tools/list", None, json!({}))
        .await;
    assert!(
        !names(&body).iter().any(|n| n.starts_with("notes_")),
        "{body}"
    );
    // a grant bound to another project still sees them (the module is on there)
    let in_beta = bound_agent(&w, "off-beta", two.beta).await;
    let body = w
        .agent_request(&in_beta, "tools/list", None, json!({}))
        .await;
    assert!(names(&body).contains(&"notes_search".to_owned()));
}

/// The agents of a person a private page is shared with read what the person reads through the
/// share, and lose it with the person (ADR-0009; NTS-FR-91). The
/// same credentials are used before and after.
#[tokio::test]
async fn an_agent_reads_a_shared_private_page_like_its_person_and_loses_it_with_the_share() {
    let w = World::new().await;
    let spaces = w.rest("GET", "/api/v1/notes/spaces", None).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let key = |page: &Value| page["key"].as_str().unwrap().to_owned();
    let top = key(&w.page(&private, "Osprey plans", "okapi top", None).await);
    let shared = w
        .page(&private, "Fictional offer", "okapi price", Some(&top))
        .await;
    let offer = key(&shared);
    let below = key(&w
        .page(&private, "Fictional terms", "okapi terms", Some(&offer))
        .await);
    let diary = key(&w
        .page(&private, "Fictional diary", "okapi diary", None)
        .await);
    let other = w.space().await;
    let open = w.page(&other, "Fictional open", "nothing", None).await;
    w.drain().await;

    let scopes = [SCOPES, &["notes:write"]].concat();
    let sets = ["notes", "notes-write"];
    let agent = w
        .agent("shared-reader", &sets, &scopes, "direct", None)
        .await;
    let limited = w
        .agent(
            "shared-limited",
            &sets,
            &scopes,
            "direct",
            Some(ResourceLimit::new([LimitedEntity {
                id: open["id"].as_str().unwrap().parse().unwrap(),
                module: "notes".to_owned(),
                reference: key(&open).parse().unwrap(),
            }])),
        )
        .await;
    let read = async |a: &mcp::AgentCreds, page: &str| {
        w.agent_call(a, "notes_get", json!({"key": page})).await
    };
    let find = async |a: &mcp::AgentCreds| {
        let body = w
            .agent_call(a, "notes_search", json!({"query": "okapi"}))
            .await;
        let mut found = keys(ok_content(&body));
        found.sort();
        found
    };
    for page in [&top, &offer, &below, &diary] {
        assert_eq!(error_code(&read(&agent, page).await), "not_found");
    }
    assert!(find(&agent).await.is_empty());

    let shares = format!("/api/v1/notes/{offer}/shares");
    let share = async |role: &str| {
        let body = json!({"user_id": TOM, "role": role});
        w.rest("POST", &shares, Some(body)).await;
        w.drain().await;
    };
    share("viewer").await;
    let body = read(&agent, &offer).await;
    let page = ok_content(&body);
    assert!(
        page["body"]["text"]
            .as_str()
            .unwrap()
            .contains("okapi price")
    );
    // Where the page is stays hidden from the agent as from the person.
    let text = page.to_string();
    for hidden in ["Osprey", &format!("\"{top}\"")] {
        assert!(!text.contains(hidden), "{hidden} in {text}");
    }
    ok_content(&read(&agent, &below).await);
    for page in [&top, &diary] {
        assert_eq!(error_code(&read(&agent, page).await), "not_found");
    }
    // It lists what is under the page, and nothing beside or above it: not under a page it cannot
    // open, and not in the space.
    let list = async |args: Value| w.agent_call(&agent, "notes_list", args).await;
    let under = list(json!({"parent": offer})).await;
    let under = ok_content(&under);
    assert_eq!(keys(under), std::slice::from_ref(&below));
    assert_eq!(under["items"][0]["parent"], json!(offer));
    assert!(keys(ok_content(&list(json!({"parent": below})).await)).is_empty());
    for args in [json!({"parent": top}), json!({"space_id": private})] {
        assert_eq!(error_code(&list(args).await), "not_found");
    }
    let mut both = vec![offer.clone(), below.clone()];
    both.sort();
    assert_eq!(find(&agent).await, both);
    // A grant limited to another page keeps to it.
    assert_eq!(error_code(&read(&limited, &offer).await), "not_found");
    assert!(find(&limited).await.is_empty());

    // No more than the person: a Viewer's agent makes no sub-page, an Editor's does, unless the
    // page's agent policy says no (NTS-FR-92).
    let create = async |n: u32| {
        let args = json!({"title": "Fictional sub-page", "parent": offer, "markdown": "text",
            "reason": "test", "idempotency_key": format!("shared-{n}")});
        w.agent_call(&agent, "notes_create", args).await
    };
    assert_eq!(error_code(&create(1).await), "forbidden");
    let tom = format!("{shares}/{}", TOM.as_uuid());
    w.rest("PATCH", &tom, Some(json!({"role": "editor"}))).await;
    ok_content(&create(2).await);
    let policy = Some(json!({"agent_policy": "read_only"}));
    w.rest("PATCH", &format!("/api/v1/notes/{offer}"), policy)
        .await;
    assert_eq!(error_code(&create(3).await), "forbidden");

    // Removed: nothing, with the same credentials, before any event is consumed.
    let gone = w.rest_as(&w.token, "DELETE", &tom, None, &[]).await;
    assert_eq!(gone.0, 204, "{}", gone.1);
    for page in [&offer, &below] {
        assert_eq!(error_code(&read(&agent, page).await), "not_found");
    }
    let under = list(json!({"parent": offer})).await;
    assert_eq!(error_code(&under), "not_found");
    assert!(find(&agent).await.is_empty());
    let late = error_code(&create(4).await);
    assert!(
        ["not_found", "invalid", "forbidden"].contains(&late.as_str()),
        "{late}"
    );
}
