//! Commands against the in-process server, in table, json and ndjson (plan D15, E3), and the
//! envelope on the wire. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use serde_json::{Value, json};
use support::{Out, TestServer, env_for, run};
use wrapt_cli::MemoryStore;

struct World {
    server: TestServer,
    token: String,
    store: MemoryStore,
    widget: String,
    gadget: String,
}

async fn world() -> World {
    let server = TestServer::start().await;
    let widget = server.widget("Fix the login page", TestServer::org()).await;
    let gadget = server.gadget("Meeting notes", TestServer::org()).await;
    server.link(&widget, &gadget, "fx_blocks").await;
    let other = server
        .widget("Second fictional widget", TestServer::org())
        .await;
    server.link(&widget, &other, "relates_to").await;
    let token = server.pat(None).await.token;
    World {
        token,
        widget: widget.key,
        gadget: gadget.key,
        server,
        store: MemoryStore::new(),
    }
}

impl World {
    async fn run(&self, format: &str, args: &[&str]) -> Out {
        let mut full = vec!["--format", format];
        full.extend_from_slice(args);
        run(&full, env_for(&self.server, Some(&self.token)), &self.store).await
    }
}

#[tokio::test]
async fn whoami_in_three_formats() {
    let w = world().await;
    let out = w.run("json", &["whoami"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = out.json();
    assert_eq!(v["kind"], "pat");
    assert!(v["user"]["handle"].is_string() && v["user"]["id"].is_string());
    assert!(v["scopes"].as_array().unwrap().len() > 2);
    // Pretty: more than one line, two-space indent.
    assert!(
        out.stdout.lines().count() > 5 && out.stdout.contains("\n  \"kind\""),
        "{}",
        out.stdout
    );

    let out = w.run("ndjson", &["whoami"]).await;
    assert_eq!(out.stdout.lines().count(), 1, "{out:?}");
    assert_eq!(out.json()["kind"], "pat");

    let out = w.run("table", &["whoami"]).await;
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["field", "value"]
    );
    assert!(
        lines
            .iter()
            .any(|l| l.starts_with("kind") && l.ends_with("pat")),
        "{}",
        out.stdout
    );
    assert!(
        lines.iter().any(|l| l.starts_with("user ")),
        "{}",
        out.stdout
    );
    w.server.shutdown().await;
}

#[tokio::test]
async fn get_and_refs_resolve_are_the_same_tool() {
    let w = world().await;
    let args = [w.widget.as_str(), w.gadget.as_str(), "WG-999"];
    let mut get = vec!["get"];
    get.extend_from_slice(&args);
    let mut resolve = vec!["refs", "resolve"];
    resolve.extend_from_slice(&args);
    let a = w.run("json", &get).await;
    let b = w.run("json", &resolve).await;
    assert_eq!(a.code, 0, "{a:?}");
    assert_eq!(a.stdout, b.stdout);
    let items = a.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["ref"], w.widget.as_str());
    assert_eq!(items[0]["state"], "active");
    assert_eq!(items[0]["title"], "Fix the login page");
    assert_eq!(items[1]["module"], "notes");
    assert_eq!(items[2], json!({"ref": "WG-999", "state": "unavailable"}));

    // ndjson: one line per item.
    let out = w.run("ndjson", &get).await;
    let lines: Vec<Value> = out
        .stdout
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines, items);

    // table: aligned columns with a header.
    let out = w.run("table", &get).await;
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 4, "{}", out.stdout);
    assert!(
        lines[0].starts_with("REF") && lines[0].contains("TITLE"),
        "{}",
        out.stdout
    );
    let title_col = lines[0].find("TITLE").unwrap();
    assert!(lines[1].starts_with(&w.widget));
    assert_eq!(&lines[1][title_col..], "Fix the login page");
    assert!(lines[3].starts_with("WG-999") && lines[3].contains("unavailable"));
    w.server.shutdown().await;
}

#[tokio::test]
async fn links_lists_both_ends_with_filters_and_formats() {
    let w = world().await;
    let out = w.run("json", &["links", &w.widget]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let v = out.json();
    assert_eq!(v["ref"], w.widget.as_str());
    assert_eq!(v["items"].as_array().unwrap().len(), 2);
    assert_eq!(v["truncated"], false);

    let out = w
        .run(
            "json",
            &[
                "links",
                &w.widget,
                "--kind",
                "fx_blocks",
                "--direction",
                "out",
                "--limit",
                "5",
            ],
        )
        .await;
    let items = out.json()["items"].as_array().unwrap().clone();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["other"]["ref"], w.gadget.as_str());

    let out = w.run("ndjson", &["links", &w.widget]).await;
    assert_eq!(out.stdout.lines().count(), 2, "{out:?}");
    for line in out.stdout.lines() {
        assert!(serde_json::from_str::<Value>(line).unwrap()["other"]["ref"].is_string());
    }

    let out = w.run("table", &["links", &w.widget]).await;
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 3, "{}", out.stdout);
    assert!(lines[0].starts_with("KIND") && lines[0].contains("REF"));
    assert!(out.stdout.contains("fx_blocks") && out.stdout.contains("Meeting notes"));

    // Paging: one item per page, then the cursor.
    let page = w
        .run("json", &["links", &w.widget, "--limit", "1"])
        .await
        .json();
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let next = w
        .run(
            "json",
            &["links", &w.widget, "--limit", "1", "--cursor", &cursor],
        )
        .await
        .json();
    assert_eq!(next["items"].as_array().unwrap().len(), 1);
    assert_ne!(
        next["items"][0]["other"]["ref"],
        page["items"][0]["other"]["ref"]
    );
    w.server.shutdown().await;
}

#[tokio::test]
async fn tools_list_and_call_accept_doc_and_wire_names() {
    let w = world().await;
    let out = w.run("json", &["tools", "list"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    let names: Vec<String> = out.json()["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .collect();
    for name in ["wrapt_whoami", "wrapt_get", "links_list"] {
        assert!(names.iter().any(|n| n == name), "{names:?}");
    }
    let out = w.run("ndjson", &["tools", "list"]).await;
    assert_eq!(out.stdout.lines().count(), names.len());
    let out = w.run("table", &["tools", "list"]).await;
    assert!(out.stdout.starts_with("NAME"), "{}", out.stdout);
    assert!(out.stdout.lines().count() == names.len() + 1);

    let direct = w.run("json", &["whoami"]).await.json();
    for name in ["wrapt.whoami", "wrapt_whoami"] {
        let out = w.run("json", &["tools", "call", name]).await;
        assert_eq!(out.code, 0, "{name}: {out:?}");
        assert_eq!(out.json(), direct);
    }
    let out = w
        .run(
            "json",
            &[
                "tools",
                "call",
                "wrapt.get",
                "--args",
                &json!({"refs": [w.widget]}).to_string(),
            ],
        )
        .await;
    assert_eq!(out.json()["items"][0]["ref"], w.widget.as_str());

    let dir = std::env::temp_dir().join(format!("wrapt-cli-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("args.json");
    std::fs::write(&file, json!({"refs": [w.gadget]}).to_string()).unwrap();
    let out = w
        .run(
            "json",
            &[
                "tools",
                "call",
                "wrapt_get",
                "--args-file",
                file.to_str().unwrap(),
            ],
        )
        .await;
    assert_eq!(out.json()["items"][0]["module"], "notes");
    let _ = std::fs::remove_dir_all(dir);
    w.server.shutdown().await;
}

#[tokio::test]
async fn api_get_post_delete_in_three_formats() {
    let w = world().await;
    let out = w.run("json", &["api", "GET", "/api/v1/fx/items"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["items"].as_array().unwrap().len(), 2);
    let out = w.run("ndjson", &["api", "get", "/api/v1/fx/items"]).await;
    assert_eq!(out.stdout.lines().count(), 2);
    let out = w.run("table", &["api", "GET", "/api/v1/fx/items"]).await;
    assert!(
        out.stdout.contains("\"items\""),
        "tables of unknown shapes are JSON: {out:?}"
    );

    let out = w
        .run(
            "json",
            &[
                "api",
                "POST",
                "/api/v1/fx/items",
                "--data",
                r#"{"title":"New"}"#,
            ],
        )
        .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json(), json!({"id": "FX-3", "echo": {"title": "New"}}));

    let out = w.run("json", &["api", "DELETE", "/api/v1/fx/empty"]).await;
    assert_eq!(out.code, 0, "{out:?}");
    assert!(out.stdout.is_empty());

    // Headers and the idempotency key: POST gets one, GET does not, an explicit one is kept.
    let post = w
        .run(
            "json",
            &["api", "POST", "/api/v1/fx/echo", "--header", "X-Test: yes"],
        )
        .await
        .json();
    assert_eq!(post["x_test"], "yes");
    assert!(
        post["idempotency_key"]
            .as_str()
            .unwrap()
            .starts_with("cli-"),
        "{post}"
    );
    let get = w
        .run("json", &["api", "GET", "/api/v1/fx/echo"])
        .await
        .json();
    assert!(get["idempotency_key"].is_null());
    let own = w
        .run(
            "json",
            &[
                "api",
                "POST",
                "/api/v1/fx/echo",
                "--header",
                "Idempotency-Key: mine-0001",
            ],
        )
        .await
        .json();
    assert_eq!(own["idempotency_key"], "mine-0001");
    w.server.shutdown().await;
}

#[tokio::test]
async fn no_token_means_no_authorization_header() {
    let s = TestServer::start().await;
    let store = MemoryStore::new();
    let out = run(
        &["--format", "json", "api", "GET", "/api/v1/fx/echo"],
        env_for(&s, None),
        &store,
    )
    .await;
    assert_eq!(out.code, 0, "{out:?}");
    assert_eq!(out.json()["authorization"], false);
    let pat = s.pat(None).await;
    let out = run(
        &["--format", "json", "api", "GET", "/api/v1/fx/echo"],
        env_for(&s, Some(&pat.token)),
        &store,
    )
    .await;
    assert_eq!(out.json()["authorization"], true);
    s.shutdown().await;
}

#[tokio::test]
async fn the_token_never_appears_in_output() {
    let w = world().await;
    for args in [
        &["whoami"][..],
        &["tools", "list"][..],
        &["api", "GET", "/api/v1/fx/echo"][..],
        &["auth", "status"][..],
    ] {
        let out = w.run("json", args).await;
        assert!(
            !out.stdout.contains(&w.token) && !out.stderr.contains(&w.token),
            "{args:?}"
        );
    }
    w.server.shutdown().await;
}
