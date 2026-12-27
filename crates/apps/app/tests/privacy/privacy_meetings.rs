//! Meetings' C15 handler through the composed app (CC3 G4, plan D9): an erasure request reaches
//! Meetings and Files and the request completes once nothing is pending; the retention sweep,
//! with an audited override and a legal hold, purges the old meeting and keeps the held one.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::people::{fetch, login};
use support::privacy::PrivacyApi;
use support::{MAYA, body_json, send};
use uuid::Uuid;
use wrapt_core::time::Clock as _;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Schema, Tx};
use wrapt_meetings::{AclInput, CreatedFrom, NewMeeting, create_meeting, meeting_acl};

const REQUESTS: &str = "/api/v1/admin/privacy/requests";
const HOLDS: &str = "/api/v1/admin/privacy/legal-holds";
const PAT_EMAIL: &str = "pat@northwind.example";

/// A meeting known to the graph (so a hold can name it by key) with a note imported at
/// `ended`, and `Pat Example` among its participants. Returns its id.
async fn meeting(p: &PrivacyApi, title: &str, ended: Timestamp) -> Uuid {
    let platform = &p.t().app.platform;
    let cx = Ctx::system("meetings.test", p.t().clock.clone());
    let mut tx = Tx::begin(&platform.db, Schema::new("meetings"), &cx)
        .await
        .unwrap();
    let acl = meeting_acl(&AclInput {
        has_content: true,
        has_media: false,
        classified: true,
        private: false,
        participants: vec![MAYA],
        owner: Some(MAYA),
    });
    let (id, _) = create_meeting(
        &platform.graph,
        &mut tx,
        &cx,
        NewMeeting {
            title: title.to_owned(),
            created_from: CreatedFrom::Granola,
            source_event_id: None,
            acl,
            project_id: None,
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let id = id.as_uuid();
    let admin = p.t().test.admin();
    sqlx::query(
        "UPDATE meetings.meeting SET actual_start = $2 - interval '30 minutes', actual_end = $2, \
           scheduled_start = $2 - interval '30 minutes', scheduled_end = $2, owner_user_id = $3, \
           status = 'imported' WHERE id = $1",
    )
    .bind(id)
    .bind(ended)
    .bind(MAYA.as_uuid())
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO meetings.capture (id, meeting_id, provider, provider_ref, owner_user_id, \
           status, summary_md) VALUES ($1, $2, 'granola', $3, $4, 'imported', $5)",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(format!("not_{}", id.simple()))
    .bind(MAYA.as_uuid())
    .bind("Pat Example agreed to the plan; write to pat@northwind.example.")
    .execute(admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO meetings.participant (id, meeting_id, display_name, email, internal, role) \
         VALUES ($1, $2, 'Pat Example', $3, false, 'attendee')",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(PAT_EMAIL)
    .execute(admin)
    .await
    .unwrap();
    id
}

async fn purged(p: &PrivacyApi, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(p.t().test.admin())
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_erasure_request_reaches_meetings_and_files_and_completes() {
    let p = PrivacyApi::new().await;
    let (_http, stop) = support::people::start_leader(&p);
    let _guard = support::people::scopeguard(stop);
    let ended = p.t().clock.now();
    let id = meeting(&p, "Weekly sync", ended).await;

    let maya = support::settings::Browser::login(p.t(), &p.api.app, MAYA).await;
    let response = send(
        &p.api.app,
        maya.request(
            "POST",
            REQUESTS,
            Some(json!({
                "request_type": "erasure",
                "subject_kind": "external_person",
                "erase_mode": "pseudonymize",
                "identifiers": {"emails": [PAT_EMAIL], "names": ["Pat Example"]},
                "notes": "Asked by the guest",
            })),
        ),
        None,
    )
    .await;
    assert_eq!(response.status().as_u16(), 200);
    let made = body_json(response).await;
    let request = made["id"].as_str().unwrap().to_owned();
    let verify = format!("{REQUESTS}/{request}:verify");
    let response = send(&p.api.app, maya.request("POST", &verify, None), None).await;
    assert_eq!(response.status().as_u16(), 200);

    let mut detail = Value::Null;
    let mut status = String::new();
    for _ in 0..8 {
        p.drain().await;
        let who = login(&p, MAYA).await;
        detail = fetch(&p, &who, &format!("{REQUESTS}/{request}")).await;
        status = detail["request"]["status"].as_str().unwrap().to_owned();
        if status == "completed" {
            break;
        }
        p.advance_days(1);
    }
    assert_eq!(status, "completed", "{}", detail["tasks"]);
    // Meetings and Files each had their task, and both finished.
    let tasks = detail["tasks"].as_array().unwrap();
    for module in ["meetings", "files"] {
        let task = tasks
            .iter()
            .find(|t| t["module"] == module)
            .unwrap_or_else(|| panic!("no task for {module}: {tasks:?}"));
        assert_eq!(task["status"], "done", "{task}");
    }
    // The guest is "External participant #1" and the summary no longer names them.
    let (name, email): (String, Option<String>) = sqlx::query_as(
        "SELECT display_name, email FROM meetings.participant WHERE meeting_id = $1",
    )
    .bind(id)
    .fetch_one(p.t().test.admin())
    .await
    .unwrap();
    assert_eq!((name.as_str(), email), ("External participant #1", None));
    let summary: String =
        sqlx::query_scalar("SELECT summary_md FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(p.t().test.admin())
            .await
            .unwrap();
    assert!(
        !summary.contains("Pat") && !summary.contains("northwind"),
        "{summary}"
    );
}

#[tokio::test]
async fn the_sweep_with_an_override_and_a_hold_purges_the_old_meeting_and_keeps_the_held_one() {
    let p = PrivacyApi::new().await;
    let now = p.t().clock.now();
    let old = Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30));
    let held = meeting(&p, "Held review", old).await;
    let free = meeting(&p, "Old review", old).await;
    let recent = meeting(&p, "Recent review", now).await;

    let maya = support::settings::Browser::login(p.t(), &p.api.app, MAYA).await;
    // 30 days old is far inside the 36-month default: nothing is due until an admin shortens it.
    let patched = send(
        &p.api.app,
        maya.request(
            "PATCH",
            "/api/v1/admin/privacy/retention/meetings.transcripts",
            Some(json!({"days": 7, "reason": "Shorter for the pilot"})),
        ),
        None,
    )
    .await;
    assert_eq!(patched.status().as_u16(), 200);
    let hold = send(
        &p.api.app,
        maya.request(
            "POST",
            HOLDS,
            Some(json!({"ref": "M-1", "reason": "Dispute pending"})),
        ),
        None,
    )
    .await;
    assert_eq!(hold.status().as_u16(), 200, "{}", body_json(hold).await);
    let _ = held;

    let run = p.t().app.platform.privacy.plan_sweep().await.unwrap();
    p.drain().await;
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT module, status FROM privacy.sweep WHERE run_id = $1 AND module = 'meetings'",
    )
    .bind(run)
    .fetch_all(p.t().test.admin())
    .await
    .unwrap();
    assert_eq!(rows, [("meetings".to_owned(), "done".to_owned())]);
    let first: Uuid = sqlx::query_scalar("SELECT id FROM meetings.meeting WHERE number = 1")
        .fetch_one(p.t().test.admin())
        .await
        .unwrap();
    assert_eq!(first, held, "M-1 is the held meeting");
    assert!(!purged(&p, held).await, "held meetings are kept");
    assert!(
        purged(&p, free).await,
        "the old meeting is purged at the override"
    );
    assert!(
        !purged(&p, recent).await,
        "a recent one is inside the window"
    );
}
