//! Multi-class access through the assembled server (plan multi-class-entities G0, ADR-0009
//! "As built (threads-ux-v2)"): a thread started by someone who holds `revenue` and `crm.pii`
//! carries both classes, so a personal token of that person narrowed to `dc:revenue` must learn
//! nothing about it from the platform projections: refs, search, realtime subscriptions and the
//! change feed. The same person's token with both `dc:` scopes keeps reading all of them.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use support::realtime::{Ws, app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, Raw, TOM, TestApp, raw, session_cx};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use wrapt_core::principal::{DataClass, Role};
use wrapt_identity::CreatePat;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

const REPO: &str = "acme/widgets";
const WORD: &str = "zephyrquartz";

async fn enable(t: &TestApp) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
    // The control plane's announce (OS4b): threads need an enabled runner profile.
    sqlx::query("WITH b AS (INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING), p AS (INSERT INTO threads.runner_profile (name, kind, enabled, implicit, backend_identity) VALUES ('default', 'k8s', true, true, 'k8s:test/default') ON CONFLICT DO NOTHING) INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at) VALUES ('default', 'legacy:control-plane', 1, false, now() + interval '10 years', now()) ON CONFLICT DO NOTHING")
        .execute(t.test.admin())
        .await
        .unwrap();
}

/// Tom holds `revenue` and `crm.pii` (a fictional grant each).
async fn grant_both(t: &TestApp) {
    for class in [DataClass::Revenue, DataClass::CrmPii] {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
             VALUES ($1, 'user', $2, $3, 'fictional test grant', $2, now())",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(TOM.as_uuid())
        .bind(class.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    }
}

/// A personal token of Tom with exactly these scopes.
async fn scoped_pat(t: &TestApp, name: &str, scopes: &[&str]) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(t, TOM, Role::Member, 60),
            CreatePat {
                name: name.to_owned(),
                scopes: Some(scopes.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

/// A request with a bearer token or a browser session.
async fn call(addr: SocketAddr, auth: &Auth, method: &str, path: &str, body: Option<Value>) -> Raw {
    let key = uuid::Uuid::now_v7().to_string();
    let bearer;
    let mut headers: Vec<(&str, &str)> = vec![];
    match auth {
        Auth::Bearer(token) => {
            bearer = format!("Bearer {token}");
            headers.push(("Authorization", bearer.as_str()));
        }
        Auth::Session(cookie, csrf) => {
            headers.push(("Cookie", cookie.as_str()));
            if method != "GET" {
                headers.push(("Origin", APP_ORIGIN));
                headers.push(("x-csrf-token", csrf.as_str()));
            }
        }
    }
    if method != "GET" {
        headers.push(("Idempotency-Key", key.as_str()));
    }
    let text = body.map(|b| b.to_string());
    if text.is_some() {
        headers.push(("Content-Type", "application/json"));
    }
    raw(addr, method, path, &headers, text.as_deref().unwrap_or("")).await
}

enum Auth {
    Bearer(String),
    Session(String, String),
}

async fn connect(addr: SocketAddr, token: &str) -> Ws {
    let mut request = format!("ws://{addr}/api/v1/ws")
        .into_client_request()
        .unwrap();
    request
        .headers_mut()
        .append("Authorization", format!("Bearer {token}").parse().unwrap());
    let (stream, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("the upgrade with a bearer token succeeds");
    Ws { stream }
}

async fn drain(t: &TestApp) {
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
    drain_until_idle(
        &t.app.jobs,
        t.test.db(),
        DrainOptions::new().with_clock(t.clock.clone()),
    )
    .await
    .unwrap();
}

/// The next text frame within `wait`; `None` on silence, a close or an error.
async fn frame_within(ws: &mut Ws, wait: Duration) -> Option<Value> {
    use futures_util::StreamExt;
    use tokio_tungstenite::tungstenite::protocol::Message;
    loop {
        match tokio::time::timeout(wait, ws.stream.next()).await {
            Ok(Some(Ok(Message::Text(text)))) => {
                return Some(serde_json::from_str(text.as_str()).unwrap());
            }
            Ok(Some(Ok(_))) => {}
            _ => return None,
        }
    }
}

/// The `error` frame for subscription `id` within `wait`, if one arrives.
async fn error_for(ws: &mut Ws, id: &str, wait: Duration) -> Option<Value> {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return None;
        }
        let frame = frame_within(ws, left).await?;
        if frame["t"] == "error" && frame["sub"] == id {
            return Some(frame);
        }
    }
}

/// Whether any frame within `wait` is a `change` naming `reference`.
async fn sees_change(ws: &mut Ws, reference: &str, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let left = deadline.saturating_duration_since(tokio::time::Instant::now());
        if left.is_zero() {
            return false;
        }
        match frame_within(ws, left).await {
            Some(frame) if frame["t"] == "change" && frame["ref"] == reference => return true,
            Some(_) => {}
            None => return false,
        }
    }
}

/// The running server with Tom's two-class thread and the two tokens.
struct World {
    listen: SocketAddr,
    key: String,
    narrow: String,
    wide: String,
    tom: Auth,
}

impl World {
    fn bearer(&self, token: &str) -> Auth {
        Auth::Bearer(token.to_owned())
    }

    /// A socket of `token` subscribed to the threads collection.
    async fn socket(&self, token: &str) -> Ws {
        let mut ws = connect(self.listen, token).await;
        let welcome = ws.hello(&[("c", "collection:threads")]).await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        ws
    }
}

/// Starts the server, makes Tom (who holds both classes) start a thread that gets both, and
/// hands the world to `check`.
async fn scenario<F, Fut>(check: F)
where
    F: FnOnce(std::sync::Arc<TestApp>, World) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let sandbox_addr = free_addr();
    let listen = free_addr();
    let seat_key =
        base64::engine::general_purpose::STANDARD.encode(b"fictional-e2e-seat-key-32-bytes!");
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &listen.to_string()),
        ("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox_addr.to_string()),
        ("WRAPT__THREADS__SEAT_KEY", &seat_key),
        ("WRAPT__THREADS__REPOS", REPO),
    ])
    .await;
    enable(&t).await;
    grant_both(&t).await;
    let (maya_cookie, maya_csrf) = login_as(&t, MAYA).await;
    let maya = Auth::Session(maya_cookie, maya_csrf);
    let (tom_cookie, tom_csrf) = login_as(&t, TOM).await;
    let narrow = scoped_pat(&t, "narrow", &["threads:read", "search:read", "dc:revenue"]).await;
    let wide = scoped_pat(
        &t,
        "wide",
        &["threads:read", "search:read", "dc:revenue", "dc:crm.pii"],
    )
    .await;
    let t = std::sync::Arc::new(t);
    let t2 = t.clone();
    Box::pin(serving(
        &t,
        listen,
        true,
        Duration::from_secs(2),
        |_| async move {
            let tom = Auth::Session(tom_cookie, tom_csrf);
            let res = call(
            listen,
            &maya,
            "POST",
            "/api/v1/threads/pool/buckets",
            Some(json!({"label": "claude-seat-tom", "provider": "anthropic", "sharing": "personal",
                "holder_id": TOM.to_string(), "plan": "Claude Max"})),
        )
        .await;
            assert_eq!(res.status, 201, "{}", res.body);
            let bucket = res.json()["id"].as_str().unwrap().to_owned();
            let res = call(
                listen,
                &maya,
                "POST",
                &format!("/api/v1/threads/pool/buckets/{bucket}/credential"),
                Some(json!({"credential_type": "claude_oauth_token",
                "secret": "sk-ant-oat01-fictional-secret-MC000001"})),
            )
            .await;
            assert_eq!(res.status, 200, "{}", res.body);
            // The first project binds the repo; a thread checks out what its project binds.
            let res = call(
                listen,
                &maya,
                "POST",
                "/api/v1/projects/default/resources",
                Some(json!({"kind": "github_repo", "external_id": REPO,
                            "config": {"base_branch": "main"}})),
            )
            .await;
            assert_eq!(res.status, 201, "{}", res.body);
            let project = "default".to_owned();
            let res = call(
                listen,
                &tom,
                "POST",
                "/api/v1/threads",
                Some(json!({"goal": format!("Review the {WORD} margin"), "project": project})),
            )
            .await;
            assert_eq!(res.status, 201, "{}", res.body);
            let key = res.json()["key"].as_str().unwrap().to_owned();
            let classes: Vec<String> =
                sqlx::query_scalar("SELECT unnest(classes::text[]) FROM threads.thread ORDER BY 1")
                    .fetch_all(t2.test.admin())
                    .await
                    .unwrap();
            assert_eq!(
                classes,
                ["crm.pii", "revenue"],
                "the thread carries both classes"
            );
            drain(&t2).await;
            check(
                t2.clone(),
                World {
                    listen,
                    key,
                    narrow,
                    wide,
                    tom,
                },
            )
            .await;
        },
    ))
    .await;
}

#[tokio::test]
async fn refs_do_not_reveal_a_multi_class_thread_to_a_narrowed_token() {
    scenario(|_, w| async move {
        let path = format!("/api/v1/refs/{}", w.key);
        let wide = call(w.listen, &w.bearer(&w.wide), "GET", &path, None).await;
        assert_eq!(wide.status, 200, "{}", wide.body);
        assert!(wide.body.contains(WORD), "wide token reads: {}", wide.body);
        let narrow = call(w.listen, &w.bearer(&w.narrow), "GET", &path, None).await;
        assert!(
            !narrow.body.contains(WORD),
            "narrowed token reads the title through refs: {} {}",
            narrow.status,
            narrow.body
        );
    })
    .await;
}

#[tokio::test]
async fn search_does_not_list_a_multi_class_thread_for_a_narrowed_token() {
    scenario(|_, w| async move {
        let query = format!("/api/v1/search?q={WORD}");
        let wide = call(w.listen, &w.bearer(&w.wide), "GET", &query, None).await;
        assert!(
            wide.body.contains(&w.key),
            "wide search must list the thread: {} {}",
            wide.status,
            wide.body
        );
        let narrow = call(w.listen, &w.bearer(&w.narrow), "GET", &query, None).await;
        assert!(
            !narrow.body.contains(&w.key),
            "narrowed search lists the thread: {}",
            narrow.body
        );
    })
    .await;
}

#[tokio::test]
async fn an_entity_subscription_to_a_multi_class_thread_is_forbidden_below_its_classes() {
    scenario(|_, w| async move {
        for (token, allowed) in [(&w.wide, true), (&w.narrow, false)] {
            let mut ws = w.socket(token).await;
            ws.send(json!({"t": "sub", "id": "e", "topic": format!("entity:{}", w.key)}))
                .await;
            // An allowed subscription is silent; a refused one answers with an `error` frame. The
            // refusal is awaited longer (it returns as soon as it arrives), so a loaded machine
            // that resolves the ref slowly does not turn a refusal into a false "allowed".
            let wait = Duration::from_secs(if allowed { 3 } else { 20 });
            let refusal = error_for(&mut ws, "e", wait).await;
            assert_eq!(
                refusal.is_some(),
                !allowed,
                "entity subscription (allowed: {allowed}): {refusal:?}"
            );
            if let Some(frame) = refusal {
                assert_eq!(frame["code"], "forbidden", "{frame}");
            }
        }
    })
    .await;
}

#[tokio::test]
async fn a_thread_update_reaches_only_a_connection_that_holds_every_class() {
    scenario(|t, w| async move {
        let mut narrow_ws = w.socket(&w.narrow).await;
        let mut wide_ws = w.socket(&w.wide).await;
        let res = call(
            w.listen,
            &w.tom,
            "PATCH",
            &format!("/api/v1/threads/{}", w.key),
            Some(json!({"title": format!("Renamed {WORD} margin review")})),
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        drain(&t).await;
        assert!(
            sees_change(&mut wide_ws, &w.key, Duration::from_secs(10)).await,
            "the wide connection receives the change"
        );
        assert!(
            !sees_change(&mut narrow_ws, &w.key, Duration::from_secs(3)).await,
            "the narrowed connection received a change frame naming {}",
            w.key
        );
    })
    .await;
}

/// A tool link from a task to a two-class thread writes a `tasks.task.updated` event
/// whose snapshot lists both classes. The activity entry keeps them and is hidden from a reader
/// that lacks the second class; so is the payload in the admin audit detail.
#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_task_link_to_a_multi_class_thread_keeps_both_classes_in_event_and_activity() {
    scenario(|t, w| async move {
        let created = call(
            w.listen,
            &w.tom,
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Margin follow-up", "visibility": "restricted"})),
        )
        .await;
        assert_eq!(created.status, 201, "{}", created.body);
        let task = created.json()["key"].as_str().unwrap().to_owned();
        let version = created.json()["version"].clone();
        let linker = scoped_pat(
            &t,
            "linker",
            &[
                "tasks:read",
                "tasks:write",
                "threads:read",
                "dc:revenue",
                "dc:crm.pii",
            ],
        )
        .await;
        let body = wrapt_mcp_body(json!({
            "name": "tasks_link",
            "arguments": {"key": task, "op": "add", "kind": "about", "target": w.key,
                "expected_version": version, "idempotency_key": "link-the-thread"}
        }));
        let bearer = format!("Bearer {linker}");
        let res = support::raw_with_host(
            w.listen,
            "localhost:5173",
            "POST",
            "/mcp",
            &[
                ("Authorization", bearer.as_str()),
                ("Content-Type", "application/json"),
                ("Accept", "application/json, text/event-stream"),
                ("MCP-Protocol-Version", "2026-07-28"),
                ("Mcp-Method", "tools/call"),
                ("Mcp-Name", "tasks_link"),
            ],
            &body,
        )
        .await;
        assert_eq!(res.status, 200, "{}", res.body);
        assert!(res.json()["result"]["isError"] != true, "{}", res.body);
        drain(&t).await;

        let (event_id, acl): (uuid::Uuid, Value) = sqlx::query_as(
            "SELECT id, acl FROM events.outbox WHERE type = 'tasks.task.updated' AND subject_ref = $1
             ORDER BY occurred_at DESC, id DESC LIMIT 1",
        )
        .bind(&task)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(acl["data_classes"], json!(["revenue", "crm.pii"]), "{acl}");

        let entries: Vec<(uuid::Uuid, Vec<String>)> = sqlx::query_as(
            "SELECT id, data_classes FROM events.activity WHERE event_id = $1",
        )
        .bind(event_id)
        .fetch_all(t.test.admin())
        .await
        .unwrap();
        let (entry, stored) = entries.first().expect("an activity entry for the link");
        assert_eq!(stored, &["revenue".to_owned(), "crm.pii".to_owned()]);
        let tom = |classes: &[DataClass]| {
            wrapt_core::principal::Principal::new(
                TOM,
                Role::Member,
                wrapt_core::principal::PrincipalKind::Session,
            )
            .with_data_classes(classes.iter().copied().collect())
        };
        let visible = |who: wrapt_core::principal::Principal| {
            let pool = t.test.admin().clone();
            let entry = *entry;
            async move {
                let mut qb = sqlx::QueryBuilder::<sqlx::Postgres>::new(
                    "SELECT a.id FROM events.activity a WHERE a.id = ",
                );
                qb.push_bind(entry).push(" AND ");
                wrapt_graph::sql::push_activity_visible(&mut qb, &who, "a").unwrap();
                qb.build_query_scalar::<uuid::Uuid>()
                    .fetch_optional(&pool)
                    .await
                    .unwrap()
                    .is_some()
            }
        };
        assert!(visible(tom(&[DataClass::Revenue, DataClass::CrmPii])).await);
        assert!(
            !visible(tom(&[DataClass::Revenue])).await,
            "a token without crm.pii must not read the link's activity"
        );

        // The entry names the thread, so a later change of the thread's ACL is rechecked (D6).
        let thread_id: uuid::Uuid = sqlx::query_scalar(
            "SELECT id FROM graph.entity WHERE prefix || '-' || number::text = $1",
        )
        .bind(&w.key)
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        let related: Vec<uuid::Uuid> =
            sqlx::query_scalar("SELECT unnest(related_ids) FROM events.activity WHERE id = $1")
                .bind(entry)
                .fetch_all(t.test.admin())
                .await
                .unwrap();
        assert_eq!(related, [thread_id], "the link entry names the target");
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'restricted', acl_principals = ARRAY[$2]::uuid[] WHERE id = $1",
        )
        .bind(thread_id)
        .bind(MAYA.as_uuid())
        .execute(t.test.admin())
        .await
        .unwrap();
        assert!(
            !visible(tom(&[DataClass::Revenue, DataClass::CrmPii])).await,
            "a principal removed from the thread no longer sees the task's link entry"
        );
        assert!(
            visible(wrapt_core::principal::Principal::system()).await,
            "the entry itself is intact; only the live ACL recheck hides it"
        );

        // The audit detail shows a payload only to a principal that holds every class of the
        // stored snapshot (`api_admin_audit.rs` covers the endpoint itself).
        let snapshot: wrapt_events::AclSnapshot = serde_json::from_value(acl).unwrap();
        let required = snapshot.required_classes().unwrap();
        assert!(wrapt_authz::holds_classes(
            &tom(&[DataClass::Revenue, DataClass::CrmPii]),
            required
        ));
        assert!(!wrapt_authz::holds_classes(
            &tom(&[DataClass::Revenue]),
            required
        ));
    })
    .await;
}

fn wrapt_mcp_body(params: Value) -> String {
    support::mcp::envelope_body(1, "tools/call", params)
}
