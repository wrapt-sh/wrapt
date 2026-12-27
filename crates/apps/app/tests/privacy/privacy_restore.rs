//! Erasures survive a database restore (SV7 G8, plan D10): a staff member and an
//! external person known only by name and email are erased, so the ledger and the sealed replay
//! records are written outside Postgres. A restore from an earlier backup is simulated by
//! emptying the `privacy` tables and putting both persons' rows back; the code path behind
//! `wrapt-server privacy restore-tombstones` then loads the tombstones and re-applies both
//! erasures, and a person who never asked is untouched. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::people::{call, fetch, leaks, login, needle, ok, person, scopeguard, start_leader};
use support::privacy::PrivacyApi;
use wrapt_core::id::UserId;
use wrapt_privacy_api::{IdentifierKind, PrivacyService as _};

const REQUESTS: &str = "/api/v1/admin/privacy/requests";

const ROWAN_EMAIL: &str = "rowan.vale@wrapt.example";
const ROWAN_NAME: &str = "Rowan Vale";
const ROWAN_HANDLE: &str = "@rowan";
const JUNO_EMAIL: &str = "juno.park@client.example";
const JUNO_NAME: &str = "Juno Park";
const PIA_EMAIL: &str = "pia.lund@wrapt.example";

/// Tasks and a page that name both persons, written by Pia in `space`.
async fn write_about_both(app: &wrapt_http::HttpApp, pia: &support::people::Person, space: &str) {
    ok(
        app,
        pia,
        "POST",
        "/api/v1/tasks",
        json!({
            "title": format!("Call {JUNO_NAME} about the renewal"),
            "description_md": format!("Write to {JUNO_EMAIL}; {ROWAN_HANDLE} ({ROWAN_NAME}, {ROWAN_EMAIL}) owns it."),
        }),
        201,
    )
    .await;
    ok(
        app,
        pia,
        "POST",
        "/api/v1/notes",
        json!({
            "space_id": space,
            "title": format!("Renewal with {JUNO_NAME}"),
            "markdown": format!("# Renewal\n\n{JUNO_NAME} ({JUNO_EMAIL}) is the buyer; {ROWAN_NAME} leads.\n\nThe last block stays.\n"),
        }),
        201,
    )
    .await;
}

/// Opens, verifies and completes an erasure request over REST.
async fn erase(p: &PrivacyApi, identifiers: Value, kind: &str, mode: &str) -> String {
    let admin = login(p, support::MAYA).await;
    let (status, made) = call(
        &p.api.app,
        &admin,
        "POST",
        REQUESTS,
        Some(json!({
            "request_type": "erasure",
            "subject_kind": kind,
            "erase_mode": mode,
            "identifiers": identifiers,
        })),
    )
    .await;
    assert_eq!(status, 200, "{made}");
    let id = made["id"].as_str().unwrap().to_owned();
    let (status, verified) = call(
        &p.api.app,
        &admin,
        "POST",
        &format!("{REQUESTS}/{id}:verify"),
        None,
    )
    .await;
    assert_eq!(status, 200, "{verified}");
    let mut status = String::new();
    let mut not_done = Vec::new();
    for _ in 0..8 {
        p.drain().await;
        let who = login(p, support::MAYA).await;
        let detail = fetch(p, &who, &format!("{REQUESTS}/{id}")).await;
        status = detail["request"]["status"].as_str().unwrap().to_owned();
        not_done = detail["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["status"] != "done")
            .map(|t| format!("{} {} {}", t["module"], t["status"], t["error"]))
            .collect();
        if status == "completed" {
            break;
        }
        p.advance_days(1);
    }
    assert_eq!(
        status, "completed",
        "the erasure of {kind} completes: {not_done:?}"
    );
    id
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_restore_from_an_earlier_backup_applies_both_erasures_again() {
    let p = PrivacyApi::new().await;
    let (http, stop) = start_leader(&p);
    let _guard = scopeguard(stop);
    let rowan_id = UserId::new();
    let _rowan = person(&p, rowan_id, ROWAN_EMAIL, ROWAN_HANDLE, ROWAN_NAME).await;
    let pia = person(&p, UserId::new(), PIA_EMAIL, "@pia", "Pia Lund").await;
    let maya = login(&p, support::MAYA).await;
    let space = ok(
        &http,
        &maya,
        "POST",
        "/api/v1/notes/spaces",
        json!({"name": "Sales", "kind": "workspace"}),
        201,
    )
    .await["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // What a backup would hold: Pia's work naming both, and a bystander's own work.
    write_about_both(&http, &pia, &space).await;
    ok(
        &http,
        &pia,
        "POST",
        "/api/v1/tasks",
        json!({
            "title": "Plan the quarter",
            "description_md": format!("Pia Lund ({PIA_EMAIL}) keeps the plan."),
        }),
        201,
    )
    .await;
    for _ in 0..3 {
        wrapt_testkit::events::drain(&p.t().app.platform.events, &p.t().app.platform.db)
            .await
            .unwrap();
        p.drain().await;
    }
    // The pages were last edited a day before the erasures (the recent-edit check of Notes reads
    // the database clock, which the manual clock does not move).
    sqlx::query("UPDATE notes.doc_update SET created_at = now() - interval '1 day'")
        .execute(p.t().test.admin())
        .await
        .unwrap();
    p.advance_days(2);

    // Both erasures complete: the ledger and the replay records are written outside Postgres.
    erase(
        &p,
        json!({"emails": [ROWAN_EMAIL], "names": [ROWAN_NAME], "handles": [ROWAN_HANDLE]}),
        "staff",
        "pseudonymize",
    )
    .await;
    erase(
        &p,
        json!({"emails": [JUNO_EMAIL], "names": [JUNO_NAME]}),
        "external_person",
        "delete",
    )
    .await;
    assert_eq!(p.files.keys("hns-test-privacy-ledger").len(), 2);
    assert_eq!(p.files.keys("hns-test-privacy-replay").len(), 2);
    let rowan_needle = needle(ROWAN_EMAIL, ROWAN_NAME, ROWAN_HANDLE);
    let juno_needle = needle(JUNO_EMAIL, JUNO_NAME, "@juno");
    assert!(leaks(&p, &rowan_needle).await.is_empty());
    assert!(leaks(&p, &juno_needle).await.is_empty());

    // The restore: a backup from before the requests. The `privacy` tables are empty again and
    // both persons' rows are back (the account as it was, and text that names them).
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'privacy' AND table_type = 'BASE TABLE'",
    )
    .fetch_all(p.t().test.admin())
    .await
    .unwrap();
    assert!(tables.iter().any(|t| t == "tombstone"), "{tables:?}");
    let list = tables
        .iter()
        .map(|t| format!("privacy.\"{t}\""))
        .collect::<Vec<_>>()
        .join(", ");
    sqlx::query(sqlx::AssertSqlSafe(format!("TRUNCATE {list} CASCADE")))
        .execute(p.t().test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE identity.\"user\" SET email = $2, handle = $3, display_name = $4, status = 'active' \
         WHERE id = $1",
    )
    .bind(rowan_id.as_uuid())
    .bind(ROWAN_EMAIL)
    .bind(ROWAN_HANDLE)
    .bind(ROWAN_NAME)
    .execute(p.t().test.admin())
    .await
    .unwrap();
    let pia = login(&p, pia.id).await;
    write_about_both(&http, &pia, &space).await;
    assert!(
        !leaks(&p, &rowan_needle).await.is_empty() && !leaks(&p, &juno_needle).await.is_empty(),
        "the backup brings both persons back"
    );
    let tombstones: i64 = sqlx::query_scalar("SELECT count(*) FROM privacy.tombstone")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(tombstones, 0);
    // Pages people edited in the last minute are not rewritten (the check reads the database
    // clock, which the test's manual clock does not move): the backup holds pages last edited a
    // day ago, and the restore runs some time after.
    sqlx::query("UPDATE notes.doc_update SET created_at = now() - interval '1 day'")
        .execute(p.t().test.admin())
        .await
        .unwrap();
    p.advance_days(2);

    // The restore command's code path.
    let report = p
        .t()
        .app
        .platform
        .privacy
        .restore_tombstones()
        .await
        .unwrap();
    let stuck: Vec<(String, String, Option<String>)> = sqlx::query_as(
        "SELECT module, status, error FROM privacy.request_task WHERE status <> 'done' ORDER BY module",
    )
    .fetch_all(p.t().test.admin())
    .await
    .unwrap();
    assert_eq!(report.failed, 0, "{report:?} {stuck:?}");
    assert_eq!(report.tombstones_loaded, 2, "{report:?}");
    assert_eq!(report.replays_applied, 2, "{report:?}");

    // Both are erased again, in every table.
    let left = [
        leaks(&p, &rowan_needle).await,
        leaks(&p, &juno_needle).await,
    ]
    .concat();
    assert!(left.is_empty(), "{}", left.join("\n"));
    // The tombstones are back, so re-ingestion of either is refused.
    let cx = wrapt_core::Ctx::system("privacy.test", p.t().clock.clone());
    for email in [ROWAN_EMAIL, JUNO_EMAIL] {
        assert!(
            p.t()
                .app
                .platform
                .privacy
                .is_tombstoned(&cx, IdentifierKind::Email, email)
                .await
                .unwrap(),
            "{email}"
        );
    }
    // The account is pseudonymous again.
    let (email, status): (String, String) =
        sqlx::query_as("SELECT email, status FROM identity.\"user\" WHERE id = $1")
            .bind(rowan_id.as_uuid())
            .fetch_one(p.t().test.admin())
            .await
            .unwrap();
    assert!(email.ends_with("@erased.invalid"), "{email}");
    assert_eq!(status, "deactivated");
    // A person who never asked is untouched: her task, her page and her account.
    let pia_tasks: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.task WHERE title = 'Plan the quarter' \
         AND description_md LIKE '%Pia Lund (pia.lund@wrapt.example)%'",
    )
    .fetch_one(p.t().test.admin())
    .await
    .unwrap();
    assert_eq!(pia_tasks, 1);
    let pia_user: Option<String> =
        sqlx::query_scalar("SELECT email FROM identity.\"user\" WHERE id = $1")
            .bind(pia.id.as_uuid())
            .fetch_optional(p.t().test.admin())
            .await
            .unwrap();
    assert_eq!(pia_user.as_deref(), Some(PIA_EMAIL));
    // The text around the erased names stays, the restored pages read through Notes.
    let reader = login(&p, support::MAYA).await;
    let keys: Vec<String> = sqlx::query_scalar("SELECT 'N-' || number::text FROM notes.note")
        .fetch_all(p.t().test.admin())
        .await
        .unwrap();
    assert!(!keys.is_empty());
    for key in keys {
        let content = fetch(&p, &reader, &format!("/api/v1/notes/{key}/content")).await;
        let text = content.to_string().to_lowercase();
        assert!(
            !text.contains("juno park")
                && !text.contains("rowan vale")
                && !text.contains(JUNO_EMAIL),
            "{key}: {content}"
        );
    }
}
