//! G8b: the archive contract through the real sandbox listener and Postgres.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use uuid::Uuid;
use wrapt_http::HttpApp;

use super::*;

const ROUTE: &str = "/api/internal/sandbox/th-1/session-archive";
const CONTENT: &str = "H4sIAAAAAAAA/wMAAAAAAAAAAAA=";
const SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
const PATH: &str = "projects/-data-workspace/fictional-session.jsonl";
const PART_BYTES: usize = 786_432;

fn upload(session: &str, sha: &str) -> Value {
    json!({
        "generation": 1, "archive_id": Uuid::now_v7(), "agent": "claude", "session_id": session,
        "part": 0, "parts": 1,
        "path": PATH, "sha256": sha, "content_b64": CONTENT
    })
}

fn split(body: &Value, content: &str, size: usize) -> Vec<Value> {
    content
        .as_bytes()
        .chunks(size)
        .enumerate()
        .map(|(part, bytes)| {
            let mut body = body.clone();
            body["part"] = json!(part);
            body["parts"] = json!(content.len().div_ceil(size));
            body["content_b64"] = json!(std::str::from_utf8(bytes).unwrap());
            body
        })
        .collect()
}

async fn fixture() -> (TestApp, HttpApp, String, Uuid) {
    let t = app("control-plane").await;
    enable(&t).await;
    let token = account(&t, "control-plane").await;
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.thread
         (id, number, title, owner_id, created_by, updated_by, created_via, updated_via, agent, model,
          platform_project_id)
         VALUES ($1, 1, 'Archive fixture', $2, $2, $2, '{}', '{}', 'claude', 'fictional-model',
          '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(support::MAYA)
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO threads.sandbox (id, thread_id, desired_state, state, generation)
         VALUES ('th-1', $1, 'running', 'pending', 1)",
    )
    .bind(id)
    .execute(t.test.admin())
    .await
    .unwrap();
    // The sandbox's profile is bound to the control-plane account (OV4a).
    sqlx::query(
        "INSERT INTO threads.runner_binding (profile, account, bound_at)
         VALUES ('default', 'control-plane', now())",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let router = wrapt_app::http::sandbox_app(&t.app).unwrap();
    (t, router, token, id)
}

async fn post(router: &HttpApp, token: &str, body: Value) -> axum::response::Response {
    send(router, req("POST", ROUTE, Some(token), Some(body)), None).await
}

async fn get(router: &HttpApp, token: &str, session: &str) -> axum::response::Response {
    send(
        router,
        req(
            "GET",
            &format!("{ROUTE}?session_id={session}"),
            Some(token),
            None,
        ),
        None,
    )
    .await
}

async fn count(t: &TestApp) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.session_archive")
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

async fn staged(t: &TestApp, archive: &Value) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM threads.session_archive_part WHERE archive_id = $1")
        .bind(
            archive["archive_id"]
                .as_str()
                .unwrap()
                .parse::<Uuid>()
                .unwrap(),
        )
        .fetch_one(t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn archive_three_parts_complete_in_order_or_on_the_last_missing_part() {
    let (t, router, token, _) = fixture().await;
    for (session, sha, order) in [
        ("ordered-session", SHA.to_owned(), [0, 1, 2]),
        ("unordered-session", "a".repeat(64), [2, 0, 1]),
    ] {
        let body = upload(session, &sha);
        let parts = split(&body, CONTENT, 12);
        assert_eq!(parts.len(), 3);
        for (index, part) in order.into_iter().enumerate() {
            let response = post(&router, &token, parts[part].clone()).await;
            assert_eq!(
                response.status(),
                200,
                "{}",
                support::body_text(response).await
            );
            let complete = index == 2;
            assert_eq!(
                body_json(response).await,
                json!({"complete": complete, "stored": complete, "sha256": sha})
            );
            if !complete {
                assert_eq!(get(&router, &token, session).await.status(), 404);
            }
        }
        let restored = body_json(get(&router, &token, session).await).await;
        assert_eq!(restored["content_b64"], CONTENT);
        assert_eq!(restored["path"], PATH);
        assert_eq!(staged(&t, &body).await, 0);
    }
    assert_eq!(count(&t).await, 2);
}

#[tokio::test]
async fn archive_identical_parts_are_noops_and_new_archives_replace_unfinished_ones() {
    let (t, router, token, _) = fixture().await;
    let body = upload("fictional-session", SHA);
    let parts = split(&body, CONTENT, 12);
    for _ in 0..2 {
        let response = post(&router, &token, parts[0].clone()).await;
        assert_eq!(response.status(), 200);
        assert_eq!(
            body_json(response).await,
            json!({"complete": false, "stored": false, "sha256": SHA})
        );
    }
    assert_eq!(staged(&t, &body).await, 1);
    let newer = upload("fictional-session", SHA);
    let newer_parts = split(&newer, CONTENT, 12);
    assert_eq!(
        post(&router, &token, newer_parts[1].clone()).await.status(),
        200
    );
    assert_eq!(staged(&t, &body).await, 0);
    assert_eq!(staged(&t, &newer).await, 1);
    assert_eq!(count(&t).await, 0);
}

#[tokio::test]
async fn archive_metadata_must_match_every_part_and_rejection_preserves_staging() {
    let (t, router, token, _) = fixture().await;
    let parts = split(&upload("fictional-session", SHA), CONTENT, 12);
    assert_eq!(post(&router, &token, parts[0].clone()).await.status(), 200);
    for (field, value) in [
        ("agent", json!("codex")),
        ("session_id", json!("different-session")),
        ("path", json!("projects/other.jsonl")),
        ("sha256", json!("a".repeat(64))),
        ("parts", json!(4)),
    ] {
        let mut body = parts[1].clone();
        body[field] = value;
        let response = post(&router, &token, body).await;
        assert_eq!(
            response.status(),
            422,
            "{field}: {}",
            support::body_text(response).await
        );
        assert_eq!(body_json(response).await["code"], "validation_failed");
        assert_eq!(staged(&t, &parts[0]).await, 1);
    }
    assert_eq!(count(&t).await, 0);
}

#[tokio::test]
async fn archive_invalid_completion_deletes_its_staging_rows() {
    let (t, router, token, _) = fixture().await;
    for content in [
        "bm90IGEgZ3ppcCBhcmNoaXZl",
        "H4sIAAAAAAAA/wMAAAAAAAAAAAA",
        "H4sIAAAAAAAA/wMAAAAAAAAAAB==",
    ] {
        let parts = split(&upload("fictional-session", SHA), content, 12);
        for part in &parts[..parts.len() - 1] {
            assert_eq!(post(&router, &token, part.clone()).await.status(), 200);
        }
        let response = post(&router, &token, parts.last().unwrap().clone()).await;
        assert_eq!(
            response.status(),
            422,
            "{}",
            support::body_text(response).await
        );
        assert_eq!(body_json(response).await["code"], "validation_failed");
        assert_eq!(staged(&t, &parts[0]).await, 0);
    }
    assert_eq!(count(&t).await, 0);
}

#[tokio::test]
async fn archive_stores_once_restores_path_and_prunes_only_the_same_session() {
    let (t, router, token, id) = fixture().await;
    let body = upload("fictional-session", SHA);
    let response = post(&router, &token, body.clone()).await;
    assert_eq!(
        response.status(),
        200,
        "{}",
        support::body_text(response).await
    );
    let response = post(&router, &token, upload("fictional-session", SHA)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(
        body_json(response).await,
        json!({"complete": true, "stored": false, "sha256": SHA})
    );
    assert_eq!(count(&t).await, 1);
    let row: (Uuid, Vec<u8>) =
        sqlx::query_as("SELECT id, content FROM threads.session_archive WHERE thread_id = $1")
            .bind(id)
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert_eq!(row.0.get_version_num(), 7);
    assert_eq!(row.1, STANDARD.decode(CONTENT).unwrap());

    let response = get(&router, &token, "fictional-session").await;
    assert_eq!(response.status(), 200);
    let restored = body_json(response).await;
    assert_eq!(restored["agent"], "claude");
    assert_eq!(restored["session_id"], "fictional-session");
    assert_eq!(restored["path"], PATH);
    assert_eq!(restored["sha256"], SHA);
    assert_eq!(restored["content_b64"], CONTENT);
    assert!(
        restored["created_at"]
            .as_str()
            .unwrap()
            .parse::<wrapt_core::Timestamp>()
            .is_ok()
    );

    let response = post(&router, &token, upload("different-session", SHA)).await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["stored"], false);
    assert_eq!(
        get(&router, &token, "different-session").await.status(),
        404
    );
    assert_eq!(count(&t).await, 1, "sha256 dedupe covers the entire thread");

    let other_sha = "a".repeat(64);
    assert_eq!(
        post(&router, &token, upload("other-session", &other_sha))
            .await
            .status(),
        200
    );
    let newer_sha = "b".repeat(64);
    let mut newer = upload("fictional-session", &newer_sha);
    newer["agent"] = json!("codex");
    newer["path"] = json!("sessions/2026/10/26/rollout-fictional-session.jsonl");
    let response = post(&router, &token, newer.clone()).await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["stored"], true);
    assert_eq!(count(&t).await, 2);
    let latest = body_json(get(&router, &token, "fictional-session").await).await;
    assert_eq!(latest["sha256"], newer_sha);
    assert_eq!(latest["agent"], "codex");
    assert_eq!(latest["path"], newer["path"]);
    let other = body_json(get(&router, &token, "other-session").await).await;
    assert_eq!(other["sha256"], other_sha);
    assert_eq!(get(&router, &token, "missing").await.status(), 404);
}

#[tokio::test]
async fn archive_idempotency_key_replay_is_conflict_with_completed_status_and_is_required() {
    let (t, router, token, _) = fixture().await;
    let body = upload("fictional-session", SHA);
    let key = Uuid::now_v7().to_string();
    for attempt in 0..2 {
        let mut request = req("POST", ROUTE, Some(&token), Some(body.clone()));
        request
            .headers_mut()
            .insert("Idempotency-Key", key.parse().unwrap());
        let response = send(&router, request, None).await;
        if attempt == 0 {
            assert_eq!(response.status(), 200);
            assert_eq!(
                body_json(response).await,
                json!({"complete": true, "stored": true, "sha256": SHA})
            );
        } else {
            assert_eq!(response.status(), 409);
            assert_eq!(
                response.headers()[header::CONTENT_TYPE],
                "application/problem+json"
            );
            let problem = body_json(response).await;
            assert_eq!(problem["code"], "conflict");
            assert_eq!(problem["completed_status"], 200);
        }
    }
    assert_eq!(count(&t).await, 1);
    assert_eq!(staged(&t, &body).await, 0);
    assert_eq!(
        get(&router, &token, "fictional-session").await.status(),
        200
    );
    let mut request = req("POST", ROUTE, Some(&token), Some(body));
    request.headers_mut().remove("Idempotency-Key");
    let response = send(&router, request, None).await;
    assert_eq!(response.status(), 428);
    assert_eq!(body_json(response).await["code"], "precondition_required");
    assert_eq!(count(&t).await, 1);
}

#[tokio::test]
async fn archive_requires_the_control_plane_and_current_generation_and_known_sandbox() {
    let (t, router, token, _) = fixture().await;
    let outsider = account(&t, "unlisted-control").await;
    for method in ["POST", "GET"] {
        let body = (method == "POST").then(|| upload("fictional-session", SHA));
        let route = format!("{ROUTE}?session_id=fictional-session");
        let response = send(
            &router,
            req(method, &route, Some(&outsider), body.clone()),
            None,
        )
        .await;
        assert_eq!(response.status(), 403);
        assert_eq!(body_json(response).await["code"], "forbidden");
        let unknown = route.replace("th-1/", "th-99/");
        let response = send(&router, req(method, &unknown, Some(&token), body), None).await;
        assert_eq!(response.status(), 404);
        assert_eq!(body_json(response).await["code"], "not_found");
    }
    let mut stale = upload("fictional-session", SHA);
    stale["generation"] = json!(0);
    let response = post(&router, &token, stale).await;
    assert_eq!(response.status(), 409);
    assert_eq!(body_json(response).await["code"], "stale_generation");
    assert_eq!(count(&t).await, 0);
    let response = send(
        &http_app(&t),
        req("POST", ROUTE, Some(&token), Some(upload("s", SHA))),
        None,
    )
    .await;
    assert_eq!(response.status(), 404, "archive is sandbox-listener only");
}

#[tokio::test]
async fn archive_invalid_uploads_are_422_problem_documents_without_quoting_content() {
    let (t, router, token, _) = fixture().await;
    let invalid = [
        ("path", "/absolute.jsonl".into()),
        ("path", "../escape.jsonl".into()),
        ("path", "projects/../escape.jsonl".into()),
        ("path", "".into()),
        ("path", "é".repeat(257)),
        ("path", "projects/fictional\0.jsonl".into()),
        ("sha256", "a".repeat(63)),
        ("sha256", "A".repeat(64)),
        ("sha256", "g".repeat(64)),
        ("agent", "unknown-agent".into()),
        ("content_b64", "not base64!".into()),
        ("content_b64", "".into()),
        ("content_b64", CONTENT.trim_end_matches('=').into()),
        ("content_b64", format!("{CONTENT}\n")),
        ("content_b64", "H4==".into()), // non-zero unused pad bits
        ("content_b64", "____".into()), // URL-safe alphabet
        ("content_b64", "Zm9v".into()), // valid base64, not gzip
    ];
    for (field, value) in invalid {
        let mut body = upload("fictional-session", SHA);
        body[field] = json!(value);
        let response = post(&router, &token, body).await;
        assert_eq!(
            response.status(),
            422,
            "{field}: {}",
            support::body_text(response).await
        );
        assert_eq!(
            response.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let problem = body_json(response).await;
        assert_eq!(problem["code"], "validation_failed");
        assert_eq!(problem["status"], 422);
        assert!(!problem.to_string().contains(CONTENT));
    }
    for (field, value) in [
        ("parts", json!(0)),
        ("parts", json!(65)),
        ("part", json!(1)),
        ("parts", json!(-1)),
        ("archive_id", json!("invalid-uuid")),
    ] {
        let mut body = upload("fictional-session", SHA);
        body[field] = value;
        let response = post(&router, &token, body).await;
        assert_eq!(response.status(), 422);
        assert_eq!(body_json(response).await["code"], "validation_failed");
    }
    for content in ["AAAA=AAA", CONTENT] {
        let mut body = upload("fictional-session", SHA);
        body["parts"] = json!(2);
        body["content_b64"] = json!(content);
        let response = post(&router, &token, body).await;
        assert_eq!(
            response.status(),
            422,
            "padding is allowed only at the end of the final part"
        );
        assert_eq!(body_json(response).await["code"], "validation_failed");
    }
    assert_eq!(count(&t).await, 0);
}

#[tokio::test]
async fn archive_part_limit_is_422_below_the_platform_limit_and_oversized_posts_are_413() {
    let (t, router, token, _) = fixture().await;
    let mut body = upload("fictional-session", SHA);
    body["content_b64"] = json!(format!("H4sI{}", "A".repeat(PART_BYTES)));
    assert!(body.to_string().len() < 1024 * 1024);
    let response = post(&router, &token, body.clone()).await;
    assert_eq!(response.status(), 422);
    assert_eq!(body_json(response).await["code"], "validation_failed");
    body["content_b64"] = json!("A".repeat(1024 * 1024));
    let request = req("POST", ROUTE, Some(&token), Some(body));
    let response = send(&router, request, None).await;
    assert_eq!(
        response.status(),
        413,
        "the archive route retains the default 1 MiB limit"
    );
    assert_eq!(body_json(response).await["code"], "payload_too_large");
    assert_eq!(count(&t).await, 0);
}

#[tokio::test]
async fn archive_accepts_32_mib_gzip_in_parts_and_rejects_a_larger_assembly() {
    let (t, router, token, _) = fixture().await;
    // A real gzip, then zeros: once another test of this process has fetched the credentials of
    // `th-1`, the server reads its archives and refuses one it cannot unpack.
    let gzip = STANDARD.decode(CONTENT).unwrap();
    let mut bytes = vec![0; 32 * 1024 * 1024];
    bytes[..gzip.len()].copy_from_slice(&gzip);
    let body = upload("large-session", SHA);
    let content = STANDARD.encode(&bytes);
    let parts = split(&body, &content, PART_BYTES);
    for (index, part) in parts.iter().enumerate() {
        assert!(part.to_string().len() < 1024 * 1024);
        let response = post(&router, &token, part.clone()).await;
        assert_eq!(
            response.status(),
            200,
            "{}",
            support::body_text(response).await
        );
        assert_eq!(
            body_json(response).await["complete"],
            index == parts.len() - 1
        );
    }
    let response = get(&router, &token, "large-session").await;
    assert_eq!(response.status(), 200);
    assert_eq!(body_json(response).await["content_b64"], content);
    assert_eq!(staged(&t, &body).await, 0);
    bytes.push(0);
    let body = upload("too-large-session", &"a".repeat(64));
    let parts = split(&body, &STANDARD.encode(&bytes), PART_BYTES);
    for part in &parts[..parts.len() - 1] {
        assert_eq!(post(&router, &token, part.clone()).await.status(), 200);
    }
    let response = post(&router, &token, parts.last().unwrap().clone()).await;
    assert_eq!(response.status(), 422);
    assert_eq!(body_json(response).await["code"], "validation_failed");
    assert_eq!(staged(&t, &body).await, 0);
    assert_eq!(count(&t).await, 1);
}

#[derive(Clone, Default)]
struct LogCapture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for LogCapture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = Self;

    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

#[tokio::test]
async fn archive_content_is_absent_from_trace_logs_and_metadata_from_info_logs() {
    let (_t, router, token, _) = fixture().await;
    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(capture.clone())
        .finish();
    let guard = tracing::subscriber::set_default(subscriber);
    assert_eq!(
        post(&router, &token, upload("fictional-session", SHA))
            .await
            .status(),
        200
    );
    assert_eq!(
        get(&router, &token, "fictional-session").await.status(),
        200
    );
    tracing::info!("archive log capture is live");
    drop(guard);
    let logs = String::from_utf8(capture.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("archive log capture is live"));
    assert!(!logs.contains(CONTENT), "archive content leaked to logs");
    for line in logs.lines().filter(|line| line.contains(" INFO ")) {
        for value in [PATH, "fictional-session"] {
            assert!(
                !line.contains(value),
                "archive metadata leaked to INFO logs"
            );
        }
    }
}
