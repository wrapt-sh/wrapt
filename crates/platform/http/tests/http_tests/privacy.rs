//! The `api.idempotency` privacy functions (SV7 G4): rows whose stored response names the
//! subject are deleted. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_core::privacy::DoneKind;
use wrapt_http::idempotency::privacy;
use wrapt_testkit::{TestDb, manual_clock, system_ctx};

const EMAIL: &str = "rowan.vale@wrapt.example";

async fn row(test: &TestDb, key: &str, response: &str) {
    sqlx::query(
        "INSERT INTO api.idempotency (principal_id, key, method, path, request_hash, state, attempt,
             access_fingerprint, status, response, created_at, updated_at, expires_at)
         VALUES ($1, $2, 'POST', '/api/v1/things', '\\x01', 'completed', $1, 'fp', 200,
             $3::jsonb, now(), now(), now() + interval '1 day')",
    )
    .bind(Uuid::now_v7())
    .bind(key)
    .bind(response)
    .execute(test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn rows_naming_the_subject_are_deleted_and_the_rest_kept() {
    let test = TestDb::new().await.unwrap();
    let cx = system_ctx(manual_clock());
    row(
        &test,
        "k1",
        &format!(r#"{{"headers":{{}},"body":{{"owner":"{EMAIL}"}},"omitted":false}}"#),
    )
    .await;
    row(
        &test,
        "k2",
        r#"{"headers":{},"body":{"owner":"someone"},"omitted":false}"#,
    )
    .await;
    let patterns = vec![format!("%{EMAIL}%")];

    let found = privacy::find(test.db(), &cx, &patterns).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].count, 1);
    let done = privacy::erase(test.db(), &cx, &patterns).await.unwrap();
    assert_eq!(done[0].kind, DoneKind::Deleted);
    assert_eq!(done[0].count, 1);
    let keys: Vec<String> = sqlx::query_scalar("SELECT key FROM api.idempotency")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(keys, ["k2"]);
    assert_eq!(
        privacy::erase(test.db(), &cx, &patterns).await.unwrap()[0].count,
        0
    );
}
