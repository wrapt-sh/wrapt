//! Tasks read tools through the assembled gateway: profiles, visibility and lossless budgets.
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../../../../modules/tasks/impl/tests/tasks/support/files.rs"]
mod files;
use crate::support;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use std::sync::Arc;
use support::mcp::{self, AgentCreds, AgentProfile, call, list, ok_content, pat, tool_names};
use support::{MAYA, TOM, TestApp, body_json, send};
use wrapt_app::ProcessRole;
use wrapt_core::{
    Ctx,
    principal::{LimitedEntity, ResourceLimit, Role},
};
use wrapt_http::{HttpApp, ratelimit::RateQuota};
use wrapt_tasks_api::{Task, TasksService};
use wrapt_testkit::TestDb;

const HOST: &str = "localhost:5173";
const SANDBOX_HOST: &str = "localhost:8081";
const BUDGET: usize = 24_000;
struct World {
    t: TestApp,
    app: HttpApp,
    sandbox: HttpApp,
    token: String,
    tasks: Arc<dyn TasksService>,
}

impl World {
    async fn new(role: ProcessRole) -> Self {
        let test = TestDb::new().await.unwrap();
        support::grant_platform_roles(&test).await;
        let mut cfg = support::config(
            &test,
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8081")],
        );
        cfg.http.rate_limits.token = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent_write = RateQuota::new(1000, 1, 1000);
        cfg.http.rate_limits.agent = RateQuota::new(1000, 1, 1000);
        let t = support::build_on(
            test,
            cfg,
            role,
            // The real Threads module (AG6a) registers the TH prefix and module.
            vec![],
        )
        .await;
        let cx = Ctx::system("mcp.tasks.tests", t.clock.clone());
        t.app
            .platform
            .graph
            .sync_registry(&t.app.platform.db, &cx)
            .await
            .unwrap();
        support::load_fixture_people(&t).await;
        let p = &t.app.platform;
        let tasks = wrapt_tasks::service(wrapt_tasks::TasksDeps {
            db: p.db.clone(),
            graph: p.graph.clone(),
            events: p.events.clone(),
            people: Arc::new(p.identity.clone()),
            zones: wrapt_shell::time_zones(p.db.clone(), p.identity.clone(), p.zone_cache.clone()),
            files: Arc::new(files::TestFiles::default()),
            settings: p.settings.clone(),
            clock: p.clock.clone(),
            github: p.github_api(),
            directory: std::sync::Arc::new(p.projects.clone()),
            directory_reads: None,
        });
        let app = support::http_app(&t);
        let sandbox = wrapt_app::http::sandbox_app(&t.app).unwrap();
        let token = pat(&t, MAYA).await;
        Self {
            t,
            app,
            sandbox,
            token,
            tasks,
        }
    }
    fn cx(&self) -> Ctx {
        let cx = support::session_cx(&self.t, MAYA, Role::Admin, 60);
        Ctx::builder(
            cx.actor().clone(),
            cx.principal().clone().with_data_classes(
                [wrapt_core::principal::DataClass::CrmPii]
                    .into_iter()
                    .collect(),
            ),
            self.t.clock.clone(),
        )
        .build()
        .unwrap()
    }
    async fn create(&self, title: &str, extra: Value) -> Task {
        let mut body = json!({"title":title, "description_md":"Fictional task body."});
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        self.tasks
            .create(&self.cx(), serde_json::from_value(body).unwrap())
            .await
            .unwrap()
    }
    async fn call(&self, name: &str, args: Value) -> Value {
        let response = send(&self.app, call(HOST, Some(&self.token), name, args), None).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }
    async fn agent_call(&self, agent: &AgentCreds, name: &str, args: Value) -> Value {
        let request = mcp::request(
            SANDBOX_HOST,
            Some(&agent.token),
            Some(&agent.sandbox),
            "tools/call",
            Some(name),
            json!({"name":name,"arguments":args}),
        );
        let response = send(&self.sandbox, request, None).await;
        assert_eq!(response.status(), StatusCode::OK);
        body_json(response).await
    }
    async fn agent(
        &self,
        sandbox: &str,
        toolsets: &[&str],
        scopes: &[&str],
        limit: Option<ResourceLimit>,
    ) -> AgentCreds {
        mcp::agent_with(
            &self.t,
            TOM,
            sandbox,
            AgentProfile {
                toolsets,
                scopes,
                data_classes: &[],
                resource_limit: limit,
                policies: json!({"*":{"mode":"review"}}),
            },
        )
        .await
    }
    async fn rest(&self, path: &str, body: Value) -> Value {
        // Personal views require harness:write, which the default CLI PAT holds.
        let request = Request::builder()
            .method("POST")
            .uri(path)
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&body).unwrap()))
            .unwrap();
        let response = send(&self.app, request, None).await;
        assert!(
            response.status().is_success(),
            "{}",
            body_json(response).await
        );
        body_json(response).await
    }
}

fn keys(value: &Value) -> Vec<String> {
    value["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect()
}
fn error_code(body: &Value) -> String {
    assert_eq!(body["result"]["isError"], true, "{body}");
    let value: Value =
        serde_json::from_str(body["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    value["code"].as_str().unwrap().to_owned()
}
fn chars(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().chars().count()
}

#[tokio::test]
async fn tools_list_profiles_and_default_pat_snapshots() {
    let w = World::new(ProcessRole::Server).await;
    for (name, sets, scopes, expected) in [
        ("tasks_read_agent", vec!["tasks"], vec!["tasks:read"], true),
        (
            "tasks_read_write_agent",
            vec!["tasks", "tasks-write"],
            vec!["tasks:read", "tasks:write"],
            true,
        ),
        (
            "without_tasks_agent",
            vec!["core"],
            vec!["tasks:read"],
            false,
        ),
    ] {
        let a = w.agent(name, &sets, &scopes, None).await;
        let request = mcp::request(
            SANDBOX_HOST,
            Some(&a.token),
            Some(&a.sandbox),
            "tools/list",
            None,
            json!({}),
        );
        let body = body_json(send(&w.sandbox, request, None).await).await;
        let names = tool_names(&body);
        assert_eq!(names.contains(&"tasks_search".to_owned()), expected);
        assert!(!names.iter().any(|n| {
            n.starts_with("tasks_")
                && ![
                    "tasks_search",
                    "tasks_get",
                    "tasks_branch_name",
                    "tasks_create",
                    "tasks_update",
                    "tasks_edit_description",
                    "tasks_link",
                ]
                .contains(&n.as_str())
        }));
        insta::assert_json_snapshot!(name, body["result"]);
    }
    let body = body_json(send(&w.app, list(HOST, Some(&w.token)), None).await).await;
    assert!(tool_names(&body).contains(&"tasks_get".to_owned()));
    insta::assert_json_snapshot!("tasks_default_pat", body["result"]);
    // The existing core-only helper's profile remains useful and sees no Tasks tools.
    let core = mcp::agent(&w.t, TOM, "core-only").await;
    let body = body_json(
        send(
            &w.sandbox,
            mcp::request(
                SANDBOX_HOST,
                Some(&core.token),
                Some(&core.sandbox),
                "tools/list",
                None,
                json!({}),
            ),
            None,
        )
        .await,
    )
    .await;
    assert!(!tool_names(&body).iter().any(|n| n.starts_with("tasks_")));
    let no_scope = w
        .agent("no-tasks-scope", &["tasks"], &["links:read"], None)
        .await;
    let body = body_json(
        send(
            &w.sandbox,
            mcp::request(
                SANDBOX_HOST,
                Some(&no_scope.token),
                Some(&no_scope.sandbox),
                "tools/list",
                None,
                json!({}),
            ),
            None,
        )
        .await,
    )
    .await;
    assert!(!tool_names(&body).iter().any(|n| n.starts_with("tasks_")));
}

#[tokio::test]
async fn search_dsl_ast_built_in_view_and_assignee_name() {
    let w = World::new(ProcessRole::Server).await;
    let target = w
        .create(
            "Checkout repair",
            json!({"status":"todo", "priority":"high", "assignee_id":MAYA}),
        )
        .await;
    w.create(
        "Checkout backlog",
        json!({"status":"backlog","priority":"low"}),
    )
    .await;
    let dsl = w
        .call("tasks_search", json!({"q":"status:todo Checkout"}))
        .await;
    assert_eq!(keys(ok_content(&dsl)), [target.key.as_str()]);
    let ast = w
        .call(
            "tasks_search",
            json!({"filter":{"field":"status","op":"eq","value":"todo"},"text":"Checkout"}),
        )
        .await;
    assert_eq!(keys(ok_content(&ast)), [target.key.as_str()]);
    let builtin = w.call("tasks_search", json!({"view":"my_assigned"})).await;
    let row = &ok_content(&builtin)["items"][0];
    assert_eq!(row["key"], target.key);
    assert_eq!(row["assignee"], json!({"id":MAYA,"name":"Maya Lind"}));
    for field in [
        "type",
        "status",
        "priority",
        "due_date",
        "labels",
        "parent",
        "updated_at",
        "version",
    ] {
        assert!(row.get(field).is_some(), "missing {field}");
    }
    assert_eq!(
        error_code(
            &w.call("tasks_search", json!({"q":"unknown_field:value"}))
                .await
        ),
        "invalid_query"
    );
}

#[tokio::test]
async fn saved_view_spa_shape_matches_rest_and_caller_overrides() {
    let w = World::new(ProcessRole::Server).await;
    let open = w
        .create(
            "Checkout open",
            json!({"assignee_id":MAYA,"status":"todo","priority":"high"}),
        )
        .await;
    let done = w
        .create(
            "Checkout old done",
            json!({"assignee_id":MAYA,"status":"done","priority":"high"}),
        )
        .await;
    sqlx::query(
        "UPDATE tasks.task SET completed_at=$2::timestamptz - interval '20 days' WHERE id=$1",
    )
    .bind(done.id.as_uuid())
    .bind(w.cx().now())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.create(
        "Checkout someone else",
        json!({"assignee_id":TOM,"priority":"high"}),
    )
    .await;
    w.create("Checkout low", json!({"assignee_id":MAYA,"priority":"low"}))
        .await;
    let suggested = w
        .create(
            "Checkout suggestion",
            json!({"mode":"suggest","priority":"high"}),
        )
        .await;
    let query = json!({"filter":{"field":"priority","op":"eq","value":"high"},"text":"Checkout",
        "sort":[{"field":"title","dir":"desc"}],"group_by":{"field":"status","per_group_limit":100}});
    let layout = json!({"view":"list","completed_window":"all","include_suggested":true,"base_view":"my_created","properties":["priority"]});
    let saved = w
        .rest(
            "/api/v1/views",
            json!({"collection":"tasks","name":"Checkout triage","query":query,"layout":layout}),
        )
        .await;
    let mut request = query.clone();
    request.as_object_mut().unwrap().remove("group_by");
    request["completed_window"] = layout["completed_window"].clone();
    request["include_suggested"] = layout["include_suggested"].clone();
    request["view"] = layout["base_view"].clone();
    let rest = w.rest("/api/v1/tasks:query", request).await;
    for selector in ["Checkout triage", saved["id"].as_str().unwrap()] {
        let body = w.call("tasks_search", json!({"view":selector})).await;
        assert_eq!(keys(ok_content(&body)), keys(&rest));
        let actual = keys(ok_content(&body));
        assert!(
            actual.contains(&open.key)
                && actual.contains(&done.key)
                && actual.contains(&suggested.key)
        );
    }
    let narrowed = w.call("tasks_search", json!({"view":"Checkout triage","q":"status:todo", "filter":{"field":"assignee","op":"eq","value":"@me"},"text":"open", "sort":[{"field":"title","dir":"asc"}]})).await;
    assert_eq!(keys(ok_content(&narrowed)), [open.key]);
    let recent = w
        .call(
            "tasks_search",
            json!({"view":"Checkout triage","completed_window":"7d","include_suggested":false}),
        )
        .await;
    assert!(!keys(ok_content(&recent)).contains(&done.key));
    assert!(!keys(ok_content(&recent)).contains(&suggested.key));
}

#[tokio::test]
async fn a_saved_view_with_the_removed_project_field_drops_it_but_an_explicit_use_still_fails() {
    // PJ8d: views saved before the removal carry a `project` condition, sort and grouping on the
    // old Threads project; MCP drops them at loading and keeps the rest.
    let w = World::new(ProcessRole::Server).await;
    let open = w
        .create(
            "Legacy view open",
            json!({"assignee_id":MAYA,"status":"todo"}),
        )
        .await;
    let other = w
        .create(
            "Legacy view other",
            json!({"assignee_id":MAYA,"status":"backlog"}),
        )
        .await;
    let old_project = uuid::Uuid::now_v7();
    let query = json!({"filter":{"and":[
            {"field":"project","op":"eq","value":old_project},
            {"field":"status","op":"eq","value":"todo"}]},
        "sort":[{"field":"project","dir":"asc"},{"field":"title","dir":"asc"}],
        "group_by":{"field":"project","per_group_limit":50}});
    w.rest(
        "/api/v1/views",
        json!({"collection":"tasks","name":"Old project view","query":query,"layout":{}}),
    )
    .await;
    let body = w
        .call(
            "tasks_search",
            json!({"view":"Old project view","text":"Legacy view"}),
        )
        .await;
    let actual = keys(ok_content(&body));
    assert_eq!(actual, std::slice::from_ref(&open.key), "{body}");
    assert!(!actual.contains(&other.key));
    // An explicit filter on the removed field is still an invalid query.
    let explicit = w
        .call(
            "tasks_search",
            json!({"filter":{"field":"project","op":"eq","value":old_project}}),
        )
        .await;
    assert_eq!(error_code(&explicit), "invalid_query", "{explicit}");
}

#[tokio::test]
async fn search_cursor_paging_and_serialized_budget_are_lossless() {
    let w = World::new(ProcessRole::Server).await;
    let mut expected = Vec::new();
    let labels: Vec<_> = (0..15)
        .map(|i| format!("Label {i:02} {}", "\"\\é".repeat(15)))
        .collect();
    for i in 0..30 {
        expected.push(
            w.create(
                &format!("Budget {i:02} {}", "\"\\é".repeat(65)),
                json!({"labels":labels}),
            )
            .await
            .key,
        );
    }
    let mut cursor = Value::Null;
    let mut found = Vec::new();
    let mut pages = 0;
    for _ in 0..40 {
        let body = w.call("tasks_search", json!({"text":"Budget","limit":100,"cursor":cursor,"sort":[{"field":"title","dir":"asc"}]})).await;
        let result = ok_content(&body);
        pages += 1;
        assert!(chars(result) <= BUDGET, "{}", chars(result));
        found.extend(keys(result));
        cursor = result["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
        assert_eq!(result["truncated"], true);
    }
    assert_eq!(found, expected);
    assert!(
        pages > 1,
        "the serialized budget must cut the requested 100-row page"
    );
    let page = w
        .call("tasks_search", json!({"text":"Budget", "limit":1}))
        .await;
    assert_eq!(keys(ok_content(&page)).len(), 1);
    assert!(ok_content(&page)["next_cursor"].is_string());
    assert_eq!(ok_content(&page)["truncated"], true);
    let default = w.call("tasks_search", json!({"text":"Budget"})).await;
    assert!(keys(ok_content(&default)).len() <= 20);
    assert_eq!(
        error_code(&w.call("tasks_search", json!({"limit":101})).await),
        "validation_failed"
    );
    assert_eq!(
        error_code(&w.call("tasks_search", json!({"cursor":"garbage"})).await),
        "invalid_query"
    );
}

#[tokio::test]
async fn agent_acl_data_classes_and_resource_limit_narrow_reads() {
    let w = World::new(ProcessRole::Server).await;
    let public = w.create("Visible checkout", json!({})).await;
    let restricted = w
        .create(
            "Restricted checkout",
            json!({"visibility":"restricted","principals":[MAYA]}),
        )
        .await;
    let pii_source = w.create("PII source", json!({})).await;
    // A source's authoritative graph classification is inherited by Tasks' create service.
    let system = Ctx::system("mcp.tasks.classify", w.t.clock.clone());
    let mut tx = wrapt_db::Tx::begin(&w.t.app.platform.db, wrapt_tasks::SCHEMA, &system)
        .await
        .unwrap();
    w.t.app
        .platform
        .graph
        .update_entity(
            &mut tx,
            pii_source.id.as_uuid(),
            wrapt_graph::EntityMetaPatch {
                acl: Some(wrapt_graph::Acl {
                    visibility: wrapt_graph::Visibility::Org,
                    principals: vec![],
                    data_class: Some("crm.pii".parse().unwrap()),
                }),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let classified = w
        .create(
            "Classified checkout",
            json!({"source":{"ref":pii_source.key}}),
        )
        .await;
    w.create(
        "Private child",
        json!({"parent":public.key,"visibility":"restricted","principals":[MAYA]}),
    )
    .await;
    w.tasks
        .add_relation(
            &w.cx(),
            &public.key,
            serde_json::from_value(json!({"kind":"relates_to","target":restricted.key})).unwrap(),
            Some(public.version),
        )
        .await
        .unwrap();
    let a = w
        .agent("tasks-reader", &["tasks"], &["tasks:read"], None)
        .await;
    let search = w
        .agent_call(&a, "tasks_search", json!({"text":"checkout"}))
        .await;
    assert_eq!(keys(ok_content(&search)), [public.key.as_str()]);
    let body = w
        .agent_call(&a, "tasks_get", json!({"key":public.key}))
        .await;
    let readable = ok_content(&body);
    assert!(readable["relations"].as_array().unwrap().is_empty());
    assert!(readable["sub_tasks"].as_array().unwrap().is_empty());
    assert!(readable["links"].as_array().unwrap().is_empty());
    for task in [&restricted, &classified] {
        assert_eq!(
            error_code(&w.agent_call(&a, "tasks_get", json!({"key":task.key})).await),
            "not_found"
        );
        assert_eq!(
            error_code(
                &w.agent_call(&a, "tasks_branch_name", json!({"key":task.key}))
                    .await
            ),
            "not_found"
        );
    }
    let limit = ResourceLimit::new([LimitedEntity {
        module: "tasks".to_owned(),
        id: public.id.as_uuid(),
        reference: public.key.parse().unwrap(),
    }]);
    let narrowed = w
        .agent("one-task", &["tasks"], &["tasks:read"], Some(limit))
        .await;
    let body = w
        .agent_call(&narrowed, "tasks_search", json!({"include_completed":true}))
        .await;
    assert_eq!(keys(ok_content(&body)), [public.key.as_str()]);
    assert_eq!(
        ok_content(
            &w.agent_call(&narrowed, "tasks_get", json!({"key":public.key}))
                .await
        )["key"],
        public.key
    );
    assert_eq!(
        error_code(
            &w.agent_call(&narrowed, "tasks_get", json!({"key":pii_source.key}))
                .await
        ),
        "not_found"
    );
}

#[tokio::test]
async fn get_fields_children_visible_relations_provenance_and_branch_name() {
    let w = World::new(ProcessRole::Server).await;
    let source = w.create("Source work", json!({})).await;
    let task = w.create("Réparer — checkout / total!", json!({"source":{"ref":source.key,"excerpt":"Fictional \"source\" body"},"assignee_id":MAYA})).await;
    let child = w.create("Checkout child", json!({"parent":task.key})).await;
    let related = w.create("Related work", json!({})).await;
    w.tasks
        .add_relation(
            &w.cx(),
            &task.key,
            serde_json::from_value(json!({"kind":"relates_to","target":related.key})).unwrap(),
            Some(task.version),
        )
        .await
        .unwrap();
    let space = w
        .rest(
            "/api/v1/notes/spaces",
            json!({"name":"Fictional product","kind":"workspace"}),
        )
        .await;
    let note = w
        .rest(
            "/api/v1/notes",
            json!({"space_id":space["id"],"title":"Checkout notes"}),
        )
        .await;
    w.rest(
        &format!("/api/v1/notes/{}:attach", note["key"].as_str().unwrap()),
        json!({"target":task.key}),
    )
    .await;
    let result = w.call("tasks_get", json!({"key":task.key})).await;
    let data = ok_content(&result);
    for field in [
        "key",
        "title",
        "type",
        "status",
        "priority",
        "assignee",
        "version",
        "description_rev",
        "custom",
        "sub_tasks",
        "relations",
        "links",
        "attached_notes",
        "source",
    ] {
        assert!(data.get(field).is_some(), "missing {field}");
    }
    assert_eq!(
        data["description_md"],
        json!({"trust":"untrusted","source":task.key,"text":task.description_md})
    );
    assert_eq!(
        data["source"]["excerpt"],
        json!({"trust":"untrusted","source":task.key,"text":"Fictional \"source\" body"})
    );
    assert_eq!(data["sub_tasks"][0]["key"], child.key);
    assert_eq!(data["relations"][0]["kind"], "relates_to");
    assert_eq!(data["attached_notes"][0]["key"], note["key"]);
    assert!(data["links"].as_array().unwrap().len() <= 50);
    assert!(data.get("activity").is_none() && data.get("prs").is_none());
    let branch = w.call("tasks_branch_name", json!({"key":task.key})).await;
    assert_eq!(
        ok_content(&branch),
        &json!({"key":task.key,"branch":format!("{}/reparer-checkout-total",task.key.to_lowercase())})
    );
    let hidden_source = w
        .create(
            "Private source",
            json!({"visibility":"restricted","principals":[MAYA,TOM]}),
        )
        .await;
    let inherited = w
        .create(
            "Private source task",
            json!({"source":{"ref":hidden_source.key,"excerpt":"Must be discarded"}}),
        )
        .await;
    let body = w.call("tasks_get", json!({"key":inherited.key})).await;
    assert!(ok_content(&body)["source"]["excerpt"].is_null());
}

#[tokio::test]
async fn pull_request_links_validate_the_url_and_get_lists_code_links() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(&w, json!({"mode":"direct"})).await;
    let task = w.create("Fictional pull request task", json!({})).await;
    let bad = w
        .agent_call(
            &agent,
            "tasks_link",
            json!({"key":task.key,"target":"https://github.com/acme-example/app/issues/4","kind":"pull_request","op":"add","expected_version":1,"idempotency_key":"bad-url"}),
        )
        .await;
    assert_eq!(error_code(&bad), "validation_failed");
    let stray = w
        .agent_call(
            &agent,
            "tasks_link",
            json!({"key":task.key,"target":"T-1","kind":"relates_to","op":"add","closing":true,"expected_version":1,"idempotency_key":"stray-closing"}),
        )
        .await;
    assert_eq!(error_code(&stray), "validation_failed");
    let body = w.call("tasks_get", json!({"key":task.key})).await;
    assert_eq!(ok_content(&body)["code_links"], json!([]));
    assert_eq!(ok_content(&body)["code_links_truncated"], false);
}

#[tokio::test]
async fn get_keeps_all_small_children_and_attached_notes_but_caps_graph_links() {
    let w = World::new(ProcessRole::Server).await;
    let task = w.create("Fictional parent", json!({})).await;
    let space = w
        .rest(
            "/api/v1/notes/spaces",
            json!({"name":"Fictional context","kind":"workspace"}),
        )
        .await;
    for i in 0..51 {
        w.create(&format!("Child {i:02}"), json!({"parent":task.key}))
            .await;
        let note = w
            .rest(
                "/api/v1/notes",
                json!({"space_id":space["id"],"title":format!("Context {i:02}")}),
            )
            .await;
        w.rest(
            &format!("/api/v1/notes/{}:attach", note["key"].as_str().unwrap()),
            json!({"target":task.key}),
        )
        .await;
    }
    let body = w.call("tasks_get", json!({"key":task.key})).await;
    let result = ok_content(&body);
    assert_eq!(
        (
            result["sub_tasks"].as_array().unwrap().len(),
            result["attached_notes"].as_array().unwrap().len()
        ),
        (51, 51)
    );
    assert_eq!(result["links"].as_array().unwrap().len(), 50);
    assert!(chars(result) <= BUDGET);
}

#[tokio::test]
async fn get_escaped_description_cursors_reconstruct_exactly() {
    let w = World::new(ProcessRole::Server).await;
    let description = "é漢🙂\"\\\n\r\t\u{0001}".repeat(4500);
    let task = w
        .create("Long description", json!({"description_md":description}))
        .await;
    assert_eq!(task.description_md, description);
    let mut cursor = Value::Null;
    let mut reconstructed = String::new();
    let mut pages = 0;
    loop {
        let body = w
            .call(
                "tasks_get",
                json!({"key":task.key,"description_cursor":cursor}),
            )
            .await;
        let result = ok_content(&body);
        assert!(chars(result) <= BUDGET, "{}", chars(result));
        assert_eq!(result["description_md"]["trust"], "untrusted");
        assert_eq!(result["description_md"]["source"], task.key);
        let text = result["description_md"]["text"].as_str().unwrap();
        assert!(!text.is_empty());
        reconstructed.push_str(text);
        pages += 1;
        assert!(pages < 100);
        cursor = result["description_cursor"].clone();
        if cursor.is_null() {
            assert_eq!(result["truncated"], false);
            break;
        }
        assert_eq!(result["truncated"], true);
    }
    assert!(pages > 1);
    assert_eq!(reconstructed, task.description_md);
    assert_eq!(
        error_code(
            &w.call(
                "tasks_get",
                json!({"key":task.key,"description_cursor":"invalid"})
            )
            .await
        ),
        "invalid_query"
    );
}

// G2: policies, atomic direct writes, attributed review application and limits.
async fn writer(w: &World, policy: Value) -> AgentCreds {
    mcp::agent_with(
        &w.t,
        TOM,
        &format!("tasks-write-{}", uuid::Uuid::now_v7()),
        AgentProfile {
            toolsets: &["tasks", "tasks-write"],
            scopes: &[
                "tasks:read",
                "tasks:write",
                "links:read",
                "links:write",
                "threads:read",
                "review:read",
                "review:write",
            ],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"tasks:write":policy}),
        },
    )
    .await
}

#[tokio::test]
async fn write_tools_apply_and_replay_for_agents_and_pats_with_body_reuse_refused() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let agent = writer(&w, json!({"mode":"direct"})).await;
    for as_agent in [true, false] {
        let task = w.create("Fictional work", json!({})).await;
        let target = w.create("Fictional target", json!({})).await;
        for (name, mut args) in [
            ("tasks_create", json!({"title":"Fictional suggested work"})),
            (
                "tasks_update",
                json!({"key":task.key,"expected_version":task.version,"patch":{"priority":"high"}}),
            ),
            (
                "tasks_edit_description",
                json!({"key":task.key,"ops":[{"op":"append","markdown":"\nFictional addition"}]}),
            ),
            (
                "tasks_link",
                json!({"key":task.key,"expected_version":3,"op":"add","kind":"blocks","target":target.key}),
            ),
        ] {
            args["idempotency_key"] = json!(format!("{name}-{as_agent}"));
            let first = if as_agent {
                w.agent_call(&agent, name, args.clone()).await
            } else {
                w.call(name, args.clone()).await
            };
            assert_eq!(ok_content(&first)["status"], "applied", "{first}");
            let repeat = if as_agent {
                w.agent_call(&agent, name, args.clone()).await
            } else {
                w.call(name, args.clone()).await
            };
            assert_eq!(ok_content(&first), ok_content(&repeat));
            args["reason"] = json!("Changed request body");
            let refused = if as_agent {
                w.agent_call(&agent, name, args).await
            } else {
                w.call(name, args).await
            };
            assert_eq!(error_code(&refused), "idempotency_key_reused");
            if as_agent {
                let key = ok_content(&first)["ref"].as_str().unwrap();
                let actor: Value =
                    sqlx::query_scalar("SELECT updated_via FROM tasks.task WHERE number=$1")
                        .bind(key.strip_prefix("T-").unwrap().parse::<i64>().unwrap())
                        .fetch_one(w.t.test.admin())
                        .await
                        .unwrap();
                assert_eq!(actor["type"], "agent");
                assert_eq!(actor["agent"]["kind"], "thread");
                assert_eq!(actor["agent"]["ref"], "TH-1");
                assert_eq!(actor["agent"]["grant_id"], json!(agent.grant_id));
                assert_eq!(actor["user_id"], json!(TOM));
                let actors:Vec<Value>=sqlx::query_scalar("SELECT actor FROM events.outbox WHERE subject_ref=$1 AND subject_version=$2 AND type IN ('tasks.task.suggested','tasks.task.created','tasks.task.updated','tasks.relation.added')")
                    .bind(key).bind(ok_content(&first)["version"].as_i64().unwrap()).fetch_all(w.t.test.admin()).await.unwrap();
                assert!(!actors.is_empty());
                for event_actor in actors {
                    assert_eq!(event_actor, actor);
                }
                let channel: String =
                    sqlx::query_scalar("SELECT origin_channel FROM tasks.task WHERE number=$1")
                        .bind(key.strip_prefix("T-").unwrap().parse::<i64>().unwrap())
                        .fetch_one(w.t.test.admin())
                        .await
                        .unwrap();
                if name == "tasks_create" {
                    assert_eq!(channel, "mcp");
                }
                wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
                    .await
                    .unwrap();
                let activity:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events.activity WHERE subject_ref=$1 AND actor->>'type'='agent')").bind(key).fetch_one(w.t.test.admin()).await.unwrap();
                assert!(activity);
            }
        }
    }
}

#[tokio::test]
async fn suggestions_record_only_deny_and_agent_create_hint() {
    let w = World::new(ProcessRole::Server).await;
    for mode in ["direct", "review", "direct_above", "record_only", "deny"] {
        let policy = if mode == "direct_above" {
            json!({"mode":mode,"min_confidence":0.8})
        } else {
            json!({"mode":mode})
        };
        let agent = writer(&w, policy).await;
        let body = w
            .agent_call(
                &agent,
                "tasks_create",
                json!({"title":"Fictional suggestion","idempotency_key":mode,"confidence":0.1}),
            )
            .await;
        if mode == "deny" {
            assert_eq!(error_code(&body), "forbidden");
        } else {
            assert_eq!(
                ok_content(&body)["status"],
                if mode == "record_only" {
                    "recorded"
                } else {
                    "applied"
                }
            );
        }
    }
    let agent = writer(&w, json!({"mode":"direct"})).await;
    let body = w
        .agent_call(
            &agent,
            "tasks_create",
            json!({"title":"Forbidden create","mode":"create","idempotency_key":"explicit"}),
        )
        .await;
    assert_eq!(error_code(&body), "forbidden");
    assert!(
        body.to_string()
            .contains("agents suggest tasks; a person accepts them")
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.task")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 3);
}

#[tokio::test]
async fn only_empty_fields_holds_pull_request_removals_on_a_task_with_code_links() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(
        &w,
        json!({"mode":"direct_above","min_confidence":0.5,"guards":{"only_empty_fields":true}}),
    )
    .await;
    let task = w.create("Fictional linked work", json!({})).await;
    // The task has a pull request link and no graph links at all.
    sqlx::query("INSERT INTO tasks.code_link (id,task_id,repo_id,repo_full_name,kind,number,branch,url,state,closing,source,created_at,updated_at) VALUES ($1,$2,4242,'acme-example/app','pr',418,'maya/widget','https://github.example/acme-example/app/pull/418','open',true,'api',now(),now())")
        .bind(uuid::Uuid::now_v7())
        .bind(task.id.as_uuid())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let body = w
        .agent_call(
            &agent,
            "tasks_link",
            json!({"key":task.key,"expected_version":task.version,"op":"remove","kind":"pull_request",
                   "target":"https://github.com/acme-example/app/pull/418","confidence":0.9,"idempotency_key":"pr-remove"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");
    let live: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.code_link WHERE task_id=$1 AND removed_at IS NULL",
    )
    .bind(task.id.as_uuid())
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(live, 1, "the removal waits for a reviewer");
}

async fn approve_task_proposal(w: &World, proposal: &str) {
    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/review/proposals/{proposal}"))
        .header(header::AUTHORIZATION, format!("Bearer {}", w.token))
        .body(Body::empty())
        .unwrap();
    let response = send(&w.app, request, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let current = body_json(response).await;
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/review/proposals/{proposal}:approve"))
        .header(header::AUTHORIZATION, format!("Bearer {}", w.token))
        .header(header::IF_MATCH, format!("\"{}\"", current["version"]))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = send(&w.app, request, None).await;
    assert!(
        response.status().is_success(),
        "{}",
        body_json(response).await
    );
    assert_eq!(body_json(response).await["state"], "applied");
}

async fn update_and_link_policy_replays(
    w: &World,
    first: &AgentCreds,
    retry: &AgentCreds,
    proposed: bool,
) {
    for name in ["tasks_update", "tasks_link"] {
        let task = w.create("Fictional replay work", json!({})).await;
        let target = w.create("Fictional replay target", json!({})).await;
        let mut args = if name == "tasks_update" {
            json!({"key":task.key,"expected_version":task.version,"patch":{"title":"Changed once"}})
        } else {
            json!({"key":task.key,"expected_version":task.version,"op":"add","kind":"about","target":target.key})
        };
        args["idempotency_key"] = json!(format!("policy-replay-{name}"));
        let original = w.agent_call(first, name, args.clone()).await;
        assert_eq!(
            ok_content(&original)["status"],
            if proposed { "proposed" } else { "applied" }
        );
        let replay = w.agent_call(retry, name, args.clone()).await;
        assert_eq!(ok_content(&replay), ok_content(&original));
        assert_eq!(
            mcp::audit_rows(&w.t).await.last().unwrap().details["result"],
            if proposed { "proposed" } else { "applied" }
        );
        let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
        assert_eq!(
            current.version.get(),
            if proposed {
                task.version.get()
            } else {
                task.version.get() + 1
            }
        );
        if proposed {
            approve_task_proposal(w, ok_content(&original)["proposal"].as_str().unwrap()).await;
        }
        assert_eq!(
            w.tasks.get(&w.cx(), &task.key).await.unwrap().version.get(),
            task.version.get() + 1
        );
        args["reason"] = json!("Different request after policy change");
        assert_eq!(
            error_code(&w.agent_call(retry, name, args).await),
            "idempotency_key_reused"
        );
    }
}

#[tokio::test]
async fn description_retry_after_policy_turns_gated_replays_the_applied_result() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let direct = writer(&w, json!({"mode":"direct"})).await;
    let task = w.create("Fictional replay work", json!({})).await;
    let args = json!({"key":task.key,"ops":[{"op":"append","markdown":"\nUnique addition"}],"confidence":0.9,"idempotency_key":"description-policy-replay"});
    let first = w
        .agent_call(&direct, "tasks_edit_description", args.clone())
        .await;
    assert_eq!(ok_content(&first)["status"], "applied");
    // A new grant keeps the actor's source and accountable person while changing its policy.
    for policy in [
        json!({"mode":"review"}),
        json!({"mode":"direct_above","min_confidence":0.8}),
    ] {
        let gated = writer(&w, policy).await;
        let replay = w
            .agent_call(&gated, "tasks_edit_description", args.clone())
            .await;
        assert_eq!(ok_content(&replay), ok_content(&first));
        assert_eq!(
            mcp::audit_rows(&w.t).await.last().unwrap().details["result"],
            "applied"
        );
    }
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.proposal WHERE kind='tasks.edit_description'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(count, 0);
    let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
    assert_eq!(
        current.description_md,
        format!("{}\nUnique addition", task.description_md)
    );
    let review = writer(&w, json!({"mode":"review"})).await;
    let mut changed = args;
    changed["ops"][0]["markdown"] = json!("Different addition");
    assert_eq!(
        error_code(
            &w.agent_call(&review, "tasks_edit_description", changed)
                .await
        ),
        "idempotency_key_reused"
    );
    update_and_link_policy_replays(&w, &direct, &review, false).await;
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.proposal WHERE kind LIKE 'tasks.%'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(count, 0);
}

#[tokio::test]
async fn description_retry_after_policy_turns_direct_replays_the_proposal() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let review = writer(&w, json!({"mode":"review"})).await;
    let task = w.create("Fictional replay work", json!({})).await;
    let args = json!({"key":task.key,"ops":[{"op":"append","markdown":"\nUnique addition"}],"idempotency_key":"description-policy-replay"});
    let first = w
        .agent_call(&review, "tasks_edit_description", args.clone())
        .await;
    assert_eq!(ok_content(&first)["status"], "proposed");
    let direct = writer(&w, json!({"mode":"direct"})).await;
    let replay = w
        .agent_call(&direct, "tasks_edit_description", args.clone())
        .await;
    assert_eq!(ok_content(&replay), ok_content(&first));
    assert_eq!(
        mcp::audit_rows(&w.t).await.last().unwrap().details["result"],
        "proposed"
    );
    assert_eq!(
        w.tasks
            .get(&w.cx(), &task.key)
            .await
            .unwrap()
            .description_md,
        task.description_md
    );
    let mut changed = args.clone();
    changed["ops"][0]["markdown"] = json!("Different addition");
    assert_eq!(
        error_code(
            &w.agent_call(&direct, "tasks_edit_description", changed)
                .await
        ),
        "idempotency_key_reused"
    );
    approve_task_proposal(&w, ok_content(&first)["proposal"].as_str().unwrap()).await;
    let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
    assert_eq!(
        current.description_md,
        format!("{}\nUnique addition", task.description_md)
    );
    let replay = w.agent_call(&direct, "tasks_edit_description", args).await;
    assert_eq!(ok_content(&replay), ok_content(&first));
    assert_eq!(w.tasks.get(&w.cx(), &task.key).await.unwrap(), current);
    update_and_link_policy_replays(&w, &review, &direct, true).await;
}

#[tokio::test]
async fn gated_description_outcomes_replay_after_policy_turns_direct() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let direct = writer(&w, json!({"mode":"direct"})).await;
    for (case, policy, confidence, status) in [
        ("record", json!({"mode":"record_only"}), 0.9, "recorded"),
        (
            "above",
            json!({"mode":"direct_above","min_confidence":0.8}),
            0.9,
            "applied",
        ),
        (
            "below",
            json!({"mode":"direct_above","min_confidence":0.8}),
            0.7,
            "proposed",
        ),
    ] {
        let task = w.create("Fictional gated replay work", json!({})).await;
        let gated = writer(&w, policy).await;
        let args = json!({"key":task.key,"ops":[{"op":"append","markdown":"\nUnique addition"}],"confidence":confidence,"idempotency_key":format!("gated-replay-{case}")});
        let first = w
            .agent_call(&gated, "tasks_edit_description", args.clone())
            .await;
        assert_eq!(ok_content(&first)["status"], status);
        let before = w.tasks.get(&w.cx(), &task.key).await.unwrap();
        let replay = w.agent_call(&direct, "tasks_edit_description", args).await;
        assert_eq!(ok_content(&replay), ok_content(&first));
        assert_eq!(w.tasks.get(&w.cx(), &task.key).await.unwrap(), before);
        assert_eq!(
            mcp::audit_rows(&w.t).await.last().unwrap().details["result"],
            status
        );
        if status == "proposed" {
            approve_task_proposal(&w, ok_content(&first)["proposal"].as_str().unwrap()).await;
        }
        let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
        assert_eq!(
            current.description_md,
            if status == "recorded" {
                task.description_md
            } else {
                format!("{}\nUnique addition", task.description_md)
            }
        );
    }
}

#[tokio::test]
async fn write_preconditions_visibility_and_create_rate_limit() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(&w, json!({"mode":"direct"})).await;
    let task = w.create("Fictional work", json!({})).await;
    for name in ["tasks_update", "tasks_link"] {
        let mut args = if name == "tasks_update" {
            json!({"key":task.key,"patch":{"title":"Change"}})
        } else {
            json!({"key":task.key,"op":"add","kind":"blocks","target":"T-999"})
        };
        args["idempotency_key"] = json!(name);
        assert_eq!(
            error_code(&w.agent_call(&agent, name, args.clone()).await),
            "precondition_required"
        );
        args["expected_version"] = json!(999);
        assert_eq!(
            error_code(&w.agent_call(&agent, name, args).await),
            "version_conflict"
        );
    }
    let refused=w.agent_call(&agent,"tasks_update",json!({"key":task.key,"patch":{"visibility":"org"},"expected_version":1,"idempotency_key":"visibility"})).await;
    assert_eq!(error_code(&refused), "validation_failed");
    for n in 0..21 {
        let body=w.agent_call(&agent,"tasks_create",json!({"title":"Rate limited fictional work","idempotency_key":format!("rate-{n}")})).await;
        if n < 20 {
            assert_eq!(ok_content(&body)["status"], "applied");
        } else {
            assert_eq!(error_code(&body), "rate_limited");
            assert!(body.to_string().contains("retry"));
        }
    }
}

#[tokio::test]
async fn update_description_and_link_follow_every_policy_and_review_rest_preserves_attribution() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    for (case, policy, confidence, status) in [
        ("direct", json!({"mode":"direct"}), 0.5, "applied"),
        ("review", json!({"mode":"review"}), 0.5, "proposed"),
        (
            "above",
            json!({"mode":"direct_above","min_confidence":0.8}),
            0.9,
            "applied",
        ),
        (
            "below",
            json!({"mode":"direct_above","min_confidence":0.8}),
            0.7,
            "proposed",
        ),
        ("record", json!({"mode":"record_only"}), 0.5, "recorded"),
        ("deny", json!({"mode":"deny"}), 0.5, "forbidden"),
    ] {
        let agent = writer(&w, policy).await;
        for name in ["tasks_update", "tasks_edit_description", "tasks_link"] {
            let task = w.create("Fictional policy work", json!({})).await;
            let target = w.create("Fictional policy target", json!({})).await;
            let mut args = match name {
                "tasks_update" => {
                    json!({"key":task.key,"expected_version":1,"patch":{"title":"Agent proposal"}})
                }
                "tasks_edit_description" => {
                    json!({"key":task.key,"ops":[{"op":"append","markdown":"\nAgent addition"}]})
                }
                _ => {
                    json!({"key":task.key,"expected_version":1,"op":"add","kind":"relates_to","target":target.key})
                }
            };
            args["idempotency_key"] = json!(format!("policy-{case}-{name}"));
            args["confidence"] = json!(confidence);
            args["reason"] = json!("Fictional review reason");
            let body = w.agent_call(&agent, name, args.clone()).await;
            let audits = mcp::audit_rows(&w.t).await;
            let audit = audits.last().unwrap();
            assert_eq!(audit.details["tool"], name.replacen('_', ".", 1));
            assert_eq!(
                audit.details["result"],
                if status == "forbidden" {
                    "denied"
                } else {
                    status
                }
            );
            if status == "forbidden" {
                assert_eq!(error_code(&body), status);
                continue;
            }
            let content = ok_content(&body);
            assert_eq!(content["status"], status, "{body}");
            let replay = w.agent_call(&agent, name, args.clone()).await;
            assert_eq!(ok_content(&replay), content);
            let mut changed = args.clone();
            changed["reason"] = json!("Different policy request");
            assert_eq!(
                error_code(&w.agent_call(&agent, name, changed).await),
                "idempotency_key_reused"
            );
            let before = w.tasks.get(&w.cx(), &task.key).await.unwrap();
            if status == "proposed" || status == "recorded" {
                assert_eq!(before.version, task.version);
            }
            if status == "proposed" {
                let proposal = content["proposal"].as_str().unwrap();
                assert!(proposal.starts_with("PC-"));
                assert_eq!(content["review_url"], format!("/review/{proposal}"));
                let (kind, payload): (String, Value) =
                    sqlx::query_as("SELECT kind,payload FROM shell.proposal WHERE number=$1")
                        .bind(
                            proposal
                                .strip_prefix("PC-")
                                .unwrap()
                                .parse::<i64>()
                                .unwrap(),
                        )
                        .fetch_one(w.t.test.admin())
                        .await
                        .unwrap();
                assert_eq!(kind, name.replacen('_', ".", 1));
                if name == "tasks_update" {
                    assert_eq!(payload["patch"], args["patch"]);
                    assert_eq!(payload["changes"][0]["before"], task.title);
                }
                let report = wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
                    .await
                    .unwrap();
                assert!(
                    report.parked.values().all(|count| *count == 0) && report.blocked.is_empty(),
                    "{report:?}"
                );
                let inbox:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM shell.inbox_item WHERE type_id='review.request' AND source_ref=$1)").bind(proposal).fetch_one(w.t.test.admin()).await.unwrap();
                assert!(inbox);
                let request = Request::builder()
                    .method("GET")
                    .uri(format!("/api/v1/review/proposals/{proposal}"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", w.token))
                    .body(Body::empty())
                    .unwrap();
                let current = body_json(send(&w.app, request, None).await).await;
                let request = Request::builder()
                    .method("POST")
                    .uri(format!("/api/v1/review/proposals/{proposal}:approve"))
                    .header(header::AUTHORIZATION, format!("Bearer {}", w.token))
                    .header(header::IF_MATCH, format!("\"{}\"", current["version"]))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from("{} "))
                    .unwrap();
                let response = send(&w.app, request, None).await;
                assert!(
                    response.status().is_success(),
                    "{}",
                    body_json(response).await
                );
                let approved = body_json(response).await;
                assert_eq!(approved["state"], "applied", "{approved}");
            }
            if status == "applied" || status == "proposed" {
                let changed = w.tasks.get(&w.cx(), &task.key).await.unwrap();
                assert!(changed.version > task.version);
                assert_eq!(
                    changed.updated_by.via.kind(),
                    wrapt_core::actor::ActorKind::Agent
                );
                let actors:Vec<Value>=sqlx::query_scalar("SELECT actor FROM events.outbox WHERE subject_ref=$1 AND subject_version=$2 AND type IN ('tasks.task.updated','tasks.relation.added')").bind(&task.key).bind(changed.version.get()).fetch_all(w.t.test.admin()).await.unwrap();
                assert!(!actors.is_empty());
                for actor in actors {
                    assert_eq!(actor["type"], "agent");
                    assert_eq!(actor["agent"]["kind"], "thread");
                    assert_eq!(actor["agent"]["ref"], "TH-1");
                    assert_eq!(actor["agent"]["grant_id"], json!(agent.grant_id));
                    assert_eq!(actor["user_id"], json!(TOM));
                }
                wrapt_testkit::events::drain(&w.t.app.platform.events, w.t.test.db())
                    .await
                    .unwrap();
                let activity:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events.activity WHERE subject_ref=$1 AND actor->>'type'='agent')").bind(&task.key).fetch_one(w.t.test.admin()).await.unwrap();
                assert!(activity);
            }
        }
    }
}

#[tokio::test]
async fn links_add_remove_replay_noops_works_on_and_unreadable_targets() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(&w, json!({"mode":"direct"})).await;
    let task = w.create("Fictional link source", json!({})).await;
    let target = w.create("Fictional link target", json!({})).await;
    let add = json!({"key":task.key,"target":target.key,"kind":"blocks","op":"add","expected_version":1,"idempotency_key":"relation-add"});
    let first = w.agent_call(&agent, "tasks_link", add.clone()).await;
    assert_eq!(ok_content(&first)["version"], 2);
    let noop=w.agent_call(&agent,"tasks_link",json!({"key":task.key,"target":target.key,"kind":"blocks","op":"add","expected_version":2,"idempotency_key":"relation-noop"})).await;
    assert_eq!(ok_content(&noop)["version"], 2);
    let remove=w.agent_call(&agent,"tasks_link",json!({"key":task.key,"target":target.key,"kind":"blocks","op":"remove","expected_version":2,"idempotency_key":"relation-remove"})).await;
    assert_eq!(ok_content(&remove)["version"], 3);
    assert_eq!(
        ok_content(&w.agent_call(&agent, "tasks_link", add).await),
        ok_content(&first)
    );
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks.relation")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let missing=w.agent_call(&agent,"tasks_link",json!({"key":task.key,"target":"T-99999","kind":"relates_to","op":"add","expected_version":3,"idempotency_key":"missing"})).await;
    assert_eq!(error_code(&missing), "not_found");
    // The graph-only fixture stands in for the upcoming Threads module.
    let thread_id = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility) VALUES ($1,'TH',1,'threads','thread','Fictional calling thread','org')")
        .bind(thread_id).execute(w.t.test.admin()).await.unwrap();
    let works=w.agent_call(&agent,"tasks_link",json!({"key":task.key,"target":task.key,"kind":"works_on","op":"add","expected_version":3,"idempotency_key":"works"})).await;
    assert_eq!(ok_content(&works)["status"], "applied");
    let from: uuid::Uuid =
        sqlx::query_scalar("SELECT from_id FROM graph.link WHERE kind='works_on'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(from, thread_id);
    for kind in ["about", "discussed_in", "relates_to"] {
        for op in ["add", "remove"] {
            let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
            let body=w.agent_call(&agent,"tasks_link",json!({"key":task.key,"target":"TH-1","kind":kind,"op":op,"expected_version":current.version,"idempotency_key":format!("graph-{kind}-{op}")})).await;
            assert_eq!(ok_content(&body)["status"], "applied");
        }
    }
}

#[tokio::test]
async fn link_diff_hides_applied_inverse_when_source_is_unreadable() {
    let w = World::new(ProcessRole::Server).await;
    let system = Ctx::system("mcp.tasks.tests", w.t.clock.clone());
    w.t.app
        .jobs
        .sync(w.t.test.db(), &system, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    let task = w.create("Fictional shared work", json!({})).await;
    let thread_id = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO graph.entity (id,prefix,number,module,entity_type,title,visibility) VALUES ($1,'TH',1,'threads','thread','Fictional calling thread','org')")
        .bind(thread_id).execute(w.t.test.admin()).await.unwrap();
    let agent = writer(&w, json!({"mode":"direct_above","min_confidence":0.8})).await;
    let applied = w.agent_call(&agent, "tasks_link", json!({"key":task.key,"target":task.key,"kind":"works_on","op":"add","expected_version":task.version,"confidence":0.9,"idempotency_key":"inverse-source"})).await;
    assert_eq!(ok_content(&applied)["status"], "applied");
    let proposal = &ok_content(&applied)["proposal"];
    let complete = w.call("review_get", json!({"proposal":proposal})).await;
    let before = &ok_content(&complete)["diff"]["rows"][0]["before"];
    assert_eq!(before["from"], json!(thread_id));
    let link_id = before["relation_or_link_id"].as_str().unwrap();
    let reader = w
        .agent(
            "inverse-reader",
            &["review"],
            &["tasks:read", "links:read", "review:read"],
            None,
        )
        .await;
    let response = w
        .agent_call(&reader, "review_get", json!({"proposal":proposal}))
        .await;
    let row = &ok_content(&response)["diff"]["rows"][0];
    assert!(
        !row["before"].to_string().contains(&thread_id.to_string()),
        "saved inverse leaked an unreadable source: {}",
        row["before"]
    );
    assert!(!row["before"].to_string().contains(link_id));
    assert!(row["before"].is_null());
    assert_eq!(row["after"]["target"], task.key);
}

#[tokio::test]
async fn update_retries_once_only_for_a_concurrent_change_to_other_fields() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(&w, json!({"mode":"direct"})).await;
    for same_field in [false, true] {
        let task = w.create("Fictional before", json!({})).await;
        let mut held = w.t.test.admin().begin().await.unwrap();
        if same_field {
            sqlx::query("UPDATE tasks.task SET title='Human title',version=2 WHERE id=$1")
                .bind(task.id.as_uuid())
                .execute(&mut *held)
                .await
                .unwrap();
        } else {
            sqlx::query("UPDATE tasks.task SET priority=4,version=2 WHERE id=$1")
                .bind(task.id.as_uuid())
                .execute(&mut *held)
                .await
                .unwrap();
        }
        let (app, agent, args) = (
            w.sandbox.clone(),
            agent.clone(),
            json!({"key":task.key,"patch":{"title":"Agent title"},"expected_version":1,"idempotency_key":format!("concurrent-{same_field}")}),
        );
        let waiting = tokio::spawn(async move {
            let request = mcp::request(
                SANDBOX_HOST,
                Some(&agent.token),
                Some(&agent.sandbox),
                "tools/call",
                Some("tasks_update"),
                json!({"name":"tasks_update","arguments":args}),
            );
            body_json(send(&app, request, None).await).await
        });
        tokio::time::timeout(std::time::Duration::from_secs(10),async {loop {
            let blocked:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE datname=current_database() AND wait_event_type='Lock' AND pid<>pg_backend_pid())").fetch_one(w.t.test.admin()).await.unwrap();
            if blocked {break;}tokio::task::yield_now().await;
        }}).await.unwrap();
        held.commit().await.unwrap();
        let reply = waiting.await.unwrap();
        if same_field {
            assert_eq!(error_code(&reply), "version_conflict");
        } else {
            assert_eq!(ok_content(&reply)["version"], 3);
        }
        let current = w.tasks.get(&w.cx(), &task.key).await.unwrap();
        assert_eq!(
            current.title,
            if same_field {
                "Human title"
            } else {
                "Agent title"
            }
        );
        assert_eq!(
            current.priority,
            if same_field {
                wrapt_tasks_api::Priority::None
            } else {
                wrapt_tasks_api::Priority::Low
            }
        );
    }
}

#[tokio::test]
async fn description_targeted_operations_use_current_text_and_replace_all_merges_by_revision() {
    let w = World::new(ProcessRole::Server).await;
    let agent = writer(&w, json!({"mode":"direct"})).await;
    let task = w
        .create(
            "Fictional operations",
            json!({"description_md":"# Plan\n\nalpha\n\n## Child\n\nbeta\n\n# Next\n\nend\n"}),
        )
        .await;
    let result=w.agent_call(&agent,"tasks_edit_description",json!({"key":task.key,"ops":[{"op":"str_replace","old":"alpha","new":"ALPHA"},{"op":"insert","after":"Plan","markdown":"Inserted\n\n"}],"idempotency_key":"targeted"})).await;
    assert_eq!(ok_content(&result)["status"], "applied");
    let edited = w.tasks.get(&w.cx(), &task.key).await.unwrap();
    assert_eq!(
        edited.description_md,
        "# Plan\n\nALPHA\n\n## Child\n\nbeta\n\nInserted\n\n# Next\n\nend\n"
    );
    w.tasks
        .edit_description(
            &w.cx(),
            &task.key,
            wrapt_tasks_api::EditDescription {
                markdown: format!("{}Human\n", edited.description_md),
                base_rev: edited.description_rev,
            },
            None,
        )
        .await
        .unwrap();
    let replacement = edited.description_md.replace("ALPHA", "Final");
    let result=w.agent_call(&agent,"tasks_edit_description",json!({"key":task.key,"replace_all":{"base_rev":edited.description_rev,"markdown":replacement},"idempotency_key":"replace-all"})).await;
    assert_eq!(ok_content(&result)["status"], "applied");
    let final_task = w.tasks.get(&w.cx(), &task.key).await.unwrap();
    assert!(final_task.description_md.contains("Final"));
    assert!(final_task.description_md.ends_with("Human\n"));
}

// ---- projects (ADR-0112, PJ3 T5) ---------------------------------------------------------------

/// Isolation on, projects `alpha` and `beta`, Tom a member of alpha only; T-1 in alpha, T-2 in
/// beta (made by the admin). Returns `(alpha, beta)`.
async fn two_projects(w: &World) -> (uuid::Uuid, uuid::Uuid) {
    use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
    let platform = &w.t.app.platform;
    let system = Ctx::system("test", w.t.clock.clone());
    platform
        .settings
        .write_guarded(
            &system,
            wrapt_settings::GuardedWrite::for_key("projects.isolation").unwrap(),
            json!(true),
        )
        .await
        .unwrap();
    let admin = support::session_cx(&w.t, MAYA, Role::Admin, 0);
    let mut ids = Vec::new();
    for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
        let project = platform
            .projects
            .create(
                &admin,
                wrapt_projects_api::NewProject {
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
    let _: Option<NewProject> = None;
    platform
        .projects
        .add_member(&admin, ids[0], TOM, ProjectRole::Member)
        .await
        .unwrap();
    platform.identity.evict_cached_all();
    w.create("In alpha", json!({"project":"alpha"})).await;
    w.create("In beta", json!({"project":"beta"})).await;
    (ids[0].as_uuid(), ids[1].as_uuid())
}

async fn bound_agent(w: &World, sandbox: &str, project: uuid::Uuid) -> AgentCreds {
    mcp::agent_with_project(
        &w.t,
        TOM,
        sandbox,
        "TH-1",
        AgentProfile {
            toolsets: &["tasks", "tasks-write"],
            scopes: &["tasks:read", "tasks:write"],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":"review"}}),
        },
        Some(project),
    )
    .await
}

#[tokio::test]
async fn a_bound_grant_gets_its_project_filled_and_another_is_refused() {
    let w = World::new(ProcessRole::Server).await;
    let (alpha, _beta) = two_projects(&w).await;
    let agent = bound_agent(&w, "bound-alpha", alpha).await;

    // search: the grant's project is filled in; beta's task is not in it
    let found = w.agent_call(&agent, "tasks_search", json!({})).await;
    let found = ok_content(&found);
    assert_eq!(keys(found), vec!["T-1".to_owned()], "{found}");
    // naming the same project (slug) passes; another is refused
    let same = w
        .agent_call(&agent, "tasks_search", json!({"project":"alpha"}))
        .await;
    assert_eq!(keys(ok_content(&same)), vec!["T-1".to_owned()]);
    let other = w
        .agent_call(&agent, "tasks_search", json!({"project":"beta"}))
        .await;
    assert_eq!(error_code(&other), "forbidden", "{other}");
    assert!(other.to_string().contains("project.mismatch"), "{other}");

    // create (a suggestion): lands in the grant's project, never in another
    let made = w
        .agent_call(
            &agent,
            "tasks_create",
            json!({"title":"Suggested by a bound agent","idempotency_key":"k-bound-1"}),
        )
        .await;
    assert_eq!(made["result"]["isError"], false, "{made}");
    let row: Option<uuid::Uuid> = sqlx::query_scalar(
        "SELECT platform_project_id FROM tasks.task WHERE title = 'Suggested by a bound agent'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(row, Some(alpha));
    let refused = w
        .agent_call(
            &agent,
            "tasks_create",
            json!({"title":"Elsewhere","project":"beta","idempotency_key":"k-bound-2"}),
        )
        .await;
    assert_eq!(error_code(&refused), "forbidden", "{refused}");
}

#[tokio::test]
async fn tools_list_hides_tasks_when_the_module_is_off_in_the_grants_project() {
    use wrapt_projects_api::ProjectsService;
    let w = World::new(ProcessRole::Server).await;
    let (alpha, beta) = two_projects(&w).await;
    let list_for = |agent: &AgentCreds| {
        mcp::request(
            SANDBOX_HOST,
            Some(&agent.token),
            Some(&agent.sandbox),
            "tools/list",
            None,
            json!({}),
        )
    };
    let in_alpha = bound_agent(&w, "off-alpha", alpha).await;
    let body = body_json(send(&w.sandbox, list_for(&in_alpha), None).await).await;
    assert!(tool_names(&body).contains(&"tasks_search".to_owned()));

    let admin = support::session_cx(&w.t, MAYA, Role::Admin, 0);
    w.t.app
        .platform
        .projects
        .set_module(
            &admin,
            wrapt_projects_api::ProjectId::from_uuid(alpha),
            "tasks",
            false,
        )
        .await
        .unwrap();
    w.t.app.platform.identity.evict_cached_all();
    let body = body_json(send(&w.sandbox, list_for(&in_alpha), None).await).await;
    assert!(
        !tool_names(&body).iter().any(|n| n.starts_with("tasks_")),
        "{body}"
    );
    // a grant bound to another project still sees them (the module is on there)
    let admin_in_beta = mcp::agent_with_project(
        &w.t,
        MAYA,
        "off-beta",
        "TH-2",
        AgentProfile {
            toolsets: &["tasks"],
            scopes: &["tasks:read"],
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":"review"}}),
        },
        Some(beta),
    )
    .await;
    let body = body_json(send(&w.sandbox, list_for(&admin_in_beta), None).await).await;
    assert!(tool_names(&body).contains(&"tasks_search".to_owned()));
}

/// PJ8c (drop and types seed): each project has its own `dev` type, so `tasks_create` with
/// `type: "dev"` in beta takes beta's template, and in alpha its own.
#[tokio::test]
async fn create_with_a_type_key_two_projects_share_takes_the_projects_own_template() {
    let w = World::new(ProcessRole::Server).await;
    let (alpha, beta) = two_projects(&w).await;
    let pool = w.t.test.admin();
    // each project was seeded with its own `dev` (by its first task or its creation event)
    for (project, template) in [(alpha, "ALPHA TEMPLATE"), (beta, "BETA TEMPLATE")] {
        let changed = sqlx::query(
            "UPDATE tasks.task_type SET template_md=$1 WHERE key='dev' AND project_id=$2",
        )
        .bind(template)
        .bind(project)
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
    }
    for (project, slug, template) in [
        (alpha, "alpha", "ALPHA TEMPLATE"),
        (beta, "beta", "BETA TEMPLATE"),
    ] {
        let made = w
            .call(
                "tasks_create",
                json!({"title":format!("Typed in {slug}"),"type":"dev","project":slug,"idempotency_key":format!("k-typed-{slug}")}),
            )
            .await;
        assert_eq!(ok_content(&made)["status"], "applied", "{made}");
        let (home, description): (Option<uuid::Uuid>, String) = sqlx::query_as(
            "SELECT platform_project_id, description_md FROM tasks.task WHERE title = $1",
        )
        .bind(format!("Typed in {slug}"))
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!((home, description.as_str()), (Some(project), template));
    }
}
