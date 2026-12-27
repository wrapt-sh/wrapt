//! The Threads chat streams through the composed server over a real socket (plan AG6a D5,
//! M5, M6): `thread/output` is persisted and replayable, `thread/delta` is ephemeral, both
//! follow the thread's ACL, and an event that was committed but never published reaches the
//! subscriber through the head reconciliation. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::realtime::{Ws, app, free_addr, login_as, serving};
use support::{APP_ORIGIN, MAYA, TOM, TestApp, raw};
use wrapt_core::Ctx;
use wrapt_core::principal::Scope;
use wrapt_identity::CreateServiceAccount;

async fn enable(t: &TestApp) {
    sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('threads.enabled', $1, 1, $2, now()) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value")
        .bind(json!({"all": true, "groups": [], "users": [], "percentage": 0}))
        .bind(json!({"type": "user", "user_id": wrapt_identity::SYSTEM_USER_ID}))
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app.platform.settings.load().await.unwrap();
}

/// A thread with a sandbox row, inserted directly (no seat pool is needed to test the stream).
async fn thread(t: &TestApp, number: i64, private_to: Option<wrapt_core::id::UserId>) {
    let id = uuid::Uuid::now_v7();
    let (visibility, principals): (&str, Vec<uuid::Uuid>) = match private_to {
        Some(u) => ("restricted", vec![u.as_uuid()]),
        None => ("org", vec![]),
    };
    sqlx::query(
        "INSERT INTO threads.thread (id, number, visibility, acl_principals, created_by, updated_by,
            created_via, updated_via, title, goal, owner_id, status, agent, model, platform_project_id)
         VALUES ($1, $2, $3, $4, $5, $5, '{}'::jsonb, '{}'::jsonb, 'Fictional thread', 'goal', $5,
            'idle', 'claude', 'claude-opus-5-5', '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(visibility)
    .bind(&principals)
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.thread_member (thread_id, user_id, role, added_by) VALUES ($1, $2, 'owner', $2)",
    )
    .bind(id)
    .bind(MAYA.as_uuid())
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, generation, attempt,
            desired_changed_at, created_at, updated_at)
         VALUES ($1, $2, 'running', 'ready', 1, 1, now(), now(), now())",
    )
    .bind(format!("th-{number}"))
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
}

async fn control_plane(t: &TestApp) -> String {
    t.app
        .platform
        .identity
        .service_accounts()
        .create(
            &Ctx::system("test", t.clock.clone()),
            CreateServiceAccount {
                name: "control-plane".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn ingest(
    addr: std::net::SocketAddr,
    token: &str,
    sandbox: &str,
    events: Vec<Value>,
) -> Value {
    let body = json!({"generation": 1, "events": events}).to_string();
    let bearer = format!("Bearer {token}");
    let res = raw(
        addr,
        "POST",
        &format!("/api/internal/sandbox/{sandbox}/events"),
        &[
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("Idempotency-Key", &uuid::Uuid::now_v7().to_string()),
        ],
        &body,
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    res.json()
}

/// A `hello` with subscriptions that name an offset to start from.
async fn hello(ws: &mut Ws, subs: &[Value]) -> Value {
    ws.send(json!({"t": "hello", "client": "test/1", "subs": subs}))
        .await;
    ws.next(Duration::from_secs(10)).await.expect("a welcome")
}

#[allow(clippy::needless_pass_by_value)]
fn event(kind: &str, data: Value) -> Value {
    json!({
        "event_id": uuid::Uuid::now_v7(),
        "at": "2026-10-25T10:00:00Z",
        "origin": "chat",
        "kind": kind,
        "data": data,
    })
}

#[tokio::test]
async fn output_is_persisted_and_replayed_and_delta_is_ephemeral_and_both_follow_the_acl() {
    let sandbox_addr = free_addr();
    let listen = free_addr();
    let t = app(&[
        ("WRAPT__SERVER__LISTEN", &listen.to_string()),
        ("WRAPT__SERVER__SANDBOX_LISTEN", &sandbox_addr.to_string()),
        ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "control-plane"),
    ])
    .await;
    enable(&t).await;
    // The control plane's account owns the profile its sandboxes are pinned to.
    sqlx::query("INSERT INTO threads.runner_binding (profile, account) VALUES ('default', 'control-plane') ON CONFLICT DO NOTHING")
        .execute(t.test.admin())
        .await
        .unwrap();
    thread(&t, 1, None).await;
    thread(&t, 2, Some(MAYA)).await;
    let token = control_plane(&t).await;
    let maya = login_as(&t, MAYA).await;
    let tom = login_as(&t, TOM).await;
    serving(&t, listen, false, Duration::from_secs(2), |_| async {
        // Events stored before anyone subscribed are replayed from `from`.
        let ack = ingest(
            sandbox_addr,
            &token,
            "th-1",
            vec![
                event("message.agent", json!({"msg_id": "m1", "text": "one"})),
                event("message.agent", json!({"msg_id": "m2", "text": "two"})),
            ],
        )
        .await;
        assert_eq!(ack["assigned"][1]["seq"], 2);

        let mut ws = Ws::connect(listen, Some(APP_ORIGIN), Some(&maya.0))
            .await
            .unwrap();
        let welcome = hello(
                &mut ws,
                &[
                json!({"id": "out", "topic": "channel:thread:TH-1/output", "from": 1}),
                json!({"id": "delta", "topic": "channel:thread:TH-1/delta"}),
                json!({"id": "private", "topic": "channel:thread:TH-2/output", "from": 1}),
            ],
        )
        .await;
        assert_eq!(welcome["t"], "welcome", "{welcome}");
        let one = ws
            .until(Duration::from_secs(5), |f| f["t"] == "chunk" && f["sub"] == "out")
            .await;
        assert_eq!(one["offset"], 1);
        assert_eq!(one["data"]["kind"], "message.agent");
        assert_eq!(one["data"]["data"]["text"], "one");
        let two = ws
            .until(Duration::from_secs(5), |f| f["t"] == "chunk" && f["sub"] == "out")
            .await;
        assert_eq!(two["offset"], 2);

        // A live batch: the stored event arrives with offset = seq, the delta on its own stream.
        ingest(
            sandbox_addr,
            &token,
            "th-1",
            vec![
                event("message.agent.delta", json!({"msg_id": "m3", "text": "thi"})),
                event("message.agent", json!({"msg_id": "m3", "text": "three"})),
            ],
        )
        .await;
        let live = ws
            .until(Duration::from_secs(5), |f| f["t"] == "chunk" && f["sub"] == "out")
            .await;
        assert_eq!(live["offset"], 3);
        assert_eq!(live["data"]["data"]["text"], "three");
        let delta = ws
            .until(Duration::from_secs(5), |f| f["t"] == "chunk" && f["sub"] == "delta")
            .await;
        assert_eq!(delta["data"]["kind"], "message.agent.delta");
        assert_eq!(delta["data"]["data"]["text"], "thi");

        // Committed, never published (the process died between the two).
        sqlx::query(
            "WITH t AS (UPDATE threads.thread SET last_seq = last_seq + 1 WHERE number = 1 RETURNING id, last_seq)
             INSERT INTO threads.event (thread_id, seq, at, generation, origin, kind, payload, event_id)
             SELECT id, last_seq, now(), 1, 'chat', 'message.agent', '{\"msg_id\":\"m4\",\"text\":\"lost?\"}'::jsonb, gen_random_uuid() FROM t",
        )
        .execute(t.test.admin())
        .await
        .unwrap();
        let recovered = ws
            .until(Duration::from_secs(10), |f| f["t"] == "chunk" && f["sub"] == "out")
            .await;
        assert_eq!(recovered["offset"], 4);
        assert_eq!(recovered["data"]["data"]["text"], "lost?");

        // The private thread is Maya's: she gets her stream; Tom is refused.
        let mut other = Ws::connect(listen, Some(APP_ORIGIN), Some(&tom.0))
            .await
            .unwrap();
        // The refusal of one subscription arrives before the welcome.
        other
            .send(json!({"t": "hello", "client": "test/1", "subs": [
                {"id": "mine", "topic": "channel:thread:TH-2/output", "from": 1},
                {"id": "open", "topic": "channel:thread:TH-1/output", "from": 4},
            ]}))
            .await;
        let refused = other
            .until(Duration::from_secs(5), |f| f["t"] == "error")
            .await;
        assert_eq!(refused["sub"], "mine");
        assert_eq!(refused["code"], "forbidden", "{refused}");
        // He can read the org-visible one.
        let seen = other
            .until(Duration::from_secs(5), |f| f["t"] == "chunk" && f["sub"] == "open")
            .await;
        assert_eq!(seen["offset"], 4);
    })
    .await;
}
