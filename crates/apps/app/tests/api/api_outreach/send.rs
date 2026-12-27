//! The send state machine through the real Gmail boundary: one provider call per message,
//! idempotency per sender, the closed failure mapping and the validation codes.

use serde_json::{Value, json};
use wrapt_integrations_google::fake::GmailFailure;

use crate::api_outreach::client::{MESSAGES, body, key, world};
use crate::support::{MAYA, TOM};

#[tokio::test]
async fn a_send_makes_one_gmail_call_and_keeps_no_body() {
    let w = world().await;
    let k = key();
    let r = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(r.body["status"], "sent");
    assert_eq!(r.body["to"], json!(["ana@acme.example"]));
    assert_eq!(r.body["cc"], json!([]));
    assert_eq!(r.body["sender"]["address"], w.tom_email);
    assert!(r.body["sent_at"].is_string());
    assert!(r.body.get("error_code").is_none());
    for field in ["body_md", "body", "text"] {
        assert!(r.body.get(field).is_none(), "{field} is never returned");
    }
    let sent = w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].raw.contains("Subject: Hello from the example team"));
    assert!(sent[0].raw.contains("ana@acme.example"));

    let (body_md, status, message): (Option<String>, String, Option<String>) = sqlx::query_as(
        "SELECT body_md, status, provider_message_id FROM outreach.send_request WHERE id = $1",
    )
    .bind(
        r.body["id"]
            .as_str()
            .unwrap()
            .parse::<uuid::Uuid>()
            .unwrap(),
    )
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(body_md, None);
    assert_eq!(status, "sent");
    assert_eq!(message.as_deref(), Some(sent[0].id.as_str()));

    // The audit entry names the sender and the recipient domains, never an address.
    let audit = w.audit("outreach.message.sent").await;
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["domains"], json!(["acme.example"]));
    assert_eq!(audit[0]["sender"], TOM.as_uuid().to_string());
    assert!(!audit[0].to_string().contains('@'), "{}", audit[0]);
}

#[tokio::test]
async fn the_same_key_is_the_same_send_and_the_provider_is_called_once() {
    let w = world().await;
    let k = key();
    let first = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(first.status, 201, "{}", first.show());
    // The same session: the platform's replay cache answers (no second call reaches the service).
    let again = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(again.status, 409, "{}", again.show());
    assert_eq!(again.body["completed_status"], 201);
    // Another session of the same person reaches the service: the same row, `200`.
    let other = w.tom_again().await;
    let replay = w.send(&other, &k, &body()).await;
    assert_eq!(replay.status, 200, "{}", replay.show());
    assert_eq!(replay.body["id"], first.body["id"]);
    assert_eq!(replay.body["status"], "sent");
    assert_eq!(w.fake.sent_messages().len(), 1);
    assert_eq!(w.rows().await, 1);
}

#[tokio::test]
async fn a_changed_payload_under_the_same_key_is_422_and_sends_nothing() {
    let w = world().await;
    let k = key();
    assert_eq!(w.send(&w.api.tom, &k, &body()).await.status, 201);
    let mut changed = body();
    changed["subject"] = json!("Another subject");
    let other = w.tom_again().await;
    let r = w.send(&other, &k, &changed).await;
    assert_eq!(r.status, 422, "{}", r.show());
    assert_eq!(r.code(), "idempotency_key_reused");
    assert_eq!(r.reason(), "idempotency_key_reused");
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn two_people_with_the_same_key_send_independently() {
    let w = world().await;
    let k = key();
    let a = w.send(&w.api.tom, &k, &body()).await;
    let b = w.send(&w.api.maya, &k, &body()).await;
    assert_eq!(
        (a.status, b.status),
        (201, 201),
        "{} {}",
        a.show(),
        b.show()
    );
    assert_ne!(a.body["id"], b.body["id"]);
    assert_eq!(w.fake.sent_messages().len(), 2);
    assert_eq!(w.rows().await, 2);
    assert_ne!(a.body["sender"]["address"], b.body["sender"]["address"]);
}

#[tokio::test]
async fn a_claim_that_is_still_sending_is_409_in_flight() {
    let w = world().await;
    let k = key();
    insert_sending(&w, TOM, &k, &body()).await;
    let r = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.reason(), "in_flight");
    assert!(w.fake.sent_messages().is_empty());
}

/// A `sending` claim of `user` for `body`, as a crashed server would leave it.
pub async fn insert_sending(
    w: &crate::api_outreach::client::World,
    user: wrapt_core::id::UserId,
    k: &str,
    b: &Value,
) {
    let request: wrapt_outreach_api::OutreachSendBody = serde_json::from_value(b.clone()).unwrap();
    let connection = w.connection_of(user).await;
    sqlx::query(
        "INSERT INTO outreach.send_request (id, sender_user_id, connection_id, idempotency_key, \
         request_fingerprint, to_addrs, cc_addrs, subject, status, sender_name, sender_address, \
         created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, 'sending', 'Fictional', 'x@wrapt.example', $9, $9, '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(uuid::Uuid::now_v7())
    .bind(user.as_uuid())
    .bind(connection)
    .bind(wrapt_outreach::testkit::validate::server_key(user.as_uuid(), k))
    .bind(wrapt_outreach::testkit::validate::fingerprint(&request))
    .bind(&request.to)
    .bind(&request.cc)
    .bind(&request.subject)
    .bind(wrapt_core::time::Clock::now(&*w.api.t.clock))
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_lost_answer_is_unknown_outcome_and_is_never_retried() {
    let w = world().await;
    w.fake.lose_response_next_send();
    let k = key();
    let r = w.send(&w.api.tom, &k, &body()).await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(r.body["status"], "failed");
    assert_eq!(r.body["error_code"], "unknown_outcome");
    assert_eq!(w.fake.sent_messages().len(), 1, "Gmail did accept it");
    let other = w.tom_again().await;
    let replay = w.send(&other, &k, &body()).await;
    assert_eq!(replay.status, 200, "{}", replay.show());
    assert_eq!(replay.body["error_code"], "unknown_outcome");
    assert_eq!(w.fake.sent_messages().len(), 1, "never retried");
    assert_eq!(w.audit("outreach.message.failed").await.len(), 1);
}

#[tokio::test]
async fn certain_provider_failures_are_stored_failed_with_their_code() {
    for (failure, code) in [
        (GmailFailure::Rejected, "provider_rejected"),
        (GmailFailure::RateLimited, "rate_limited"),
        (GmailFailure::Server, "transient"),
    ] {
        let w = world().await;
        w.fake.fail_next_send(failure);
        let r = w.send(&w.api.tom, &key(), &body()).await;
        assert_eq!(r.status, 201, "{}", r.show());
        assert_eq!(r.body["status"], "failed", "{failure:?}");
        assert_eq!(r.body["error_code"], code, "{failure:?}");
        assert!(w.fake.sent_messages().is_empty());
        assert_eq!(w.rows().await, 1);
    }
}

#[tokio::test]
async fn losing_gmail_send_during_the_call_is_409_mail_not_enabled_with_no_row() {
    let w = world().await;
    w.fake.revoke_gmail_scope();
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.code(), "conflict");
    assert_eq!(r.reason(), "mail_not_enabled");
    assert_eq!(w.rows().await, 0, "no row is stored");
    assert!(w.fake.sent_messages().is_empty());
    // The connection now says so: the next attempt is refused before any claim.
    let again = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!((again.status, again.reason()), (409, "mail_not_enabled"));
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn a_revoked_grant_ends_in_409_reconnect_needed_with_no_new_row() {
    let w = world().await;
    w.fake.revoke_grant();
    w.fake.expire_access_tokens();
    // The first attempt meets the dead grant at Google: the connector's own answer (a refused
    // token is a certain, retryable failure) or the reconnect prompt.
    let first = w.send(&w.api.tom, &key(), &body()).await;
    assert!(
        (first.status == 201 && first.body["status"] == "failed")
            || (first.status == 409 && first.reason() == "reconnect_needed"),
        "{}",
        first.show()
    );
    let rows = w.rows().await;
    // Once the connection is `needs_reauth` every attempt is the reconnect prompt, no claim.
    let status: String = sqlx::query_scalar(
        "SELECT status FROM integrations.connection WHERE owner_user_id = $1 AND provider = 'google'",
    )
    .bind(TOM.as_uuid())
    .fetch_one(w.api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(status, "needs_reauth");
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.code(), "conflict");
    assert_eq!(r.reason(), "reconnect_needed");
    assert_eq!(w.rows().await, rows, "no claim for the refused attempt");
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn a_person_who_never_enabled_email_is_409_mail_not_enabled() {
    let w = crate::api_outreach::client::bare().await;
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(
        (r.status, r.reason()),
        (409, "mail_not_enabled"),
        "{}",
        r.show()
    );
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn validation_failures_are_422_with_their_field_codes_and_send_nothing() {
    let w = world().await;
    let cases: Vec<(Value, &str)> = vec![
        (
            json!({"to": ["ana@acme.example"], "subject": "Hi\r\nBcc: eve@evil.example", "body_md": "x"}),
            "header_injection",
        ),
        (
            json!({"to": ["ana@acme.example\r\nBcc: eve@evil.example"], "subject": "Hi", "body_md": "x"}),
            "header_injection",
        ),
        (
            json!({"to": ["not an address"], "subject": "Hi", "body_md": "x"}),
            "invalid_recipient",
        ),
        (
            json!({"to": ["ana@acme.example"], "subject": "x".repeat(201), "body_md": "x"}),
            "subject_too_long",
        ),
        (
            json!({"to": ["ana@acme.example"], "subject": "Hi", "body_md": "x".repeat(102_401)}),
            "body_too_large",
        ),
        (
            json!({"to": ["ana@acme.example"], "subject": "Hi", "body_md": "x",
                   "source_ref": {"kind": "meeting", "ref": "L-1"}}),
            "source_forbidden",
        ),
    ];
    for (b, code) in cases {
        let r = w.send(&w.api.tom, &key(), &b).await;
        assert_eq!(r.status, 422, "{code}: {}", r.show());
        assert_eq!(r.code(), "validation_failed");
        assert_eq!(r.field_codes(), vec![code.to_owned()], "{}", r.show());
    }
    assert!(w.fake.sent_messages().is_empty());
    assert_eq!(w.rows().await, 0);
}

#[tokio::test]
async fn at_most_twenty_recipients_to_and_cc_together() {
    let w = world().await;
    let list = |n: usize, p: &str| -> Vec<String> {
        (0..n).map(|i| format!("{p}{i}@acme.example")).collect()
    };
    let mut b = body();
    b["to"] = json!(list(12, "t"));
    b["cc"] = json!(list(8, "c"));
    let ok = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(ok.status, 201, "{}", ok.show());
    b["cc"] = json!(list(9, "d"));
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 422, "{}", r.show());
    assert_eq!(r.field_codes(), vec!["too_many_recipients"]);
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn the_idempotency_key_header_is_required() {
    let w = world().await;
    let (status, value, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "POST",
            MESSAGES,
            Some(&body()),
            // The helper adds a key unless one is named: name a blank one the layer refuses.
            &[("Idempotency-Key", "")],
        )
        .await;
    assert!(status == 400 || status == 422, "{status} {value}");
    assert!(w.fake.sent_messages().is_empty());
}

#[tokio::test]
async fn a_meeting_source_is_unavailable_not_an_error_page_while_meetings_is_not_enabled() {
    let w = world().await;
    for state in ["disabled", "maintenance", "purged"] {
        sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'meetings'")
            .bind(state)
            .execute(w.api.t.test.admin())
            .await
            .unwrap();
        let t = &w.api.t.app.platform;
        t.plugin_gate.refresh(&t.plugins).await.unwrap();
        let mut b = body();
        b["source_ref"] = json!({"kind": "meeting", "ref": "M-1"});
        let r = w.send(&w.api.tom, &key(), &b).await;
        // The answer is the outreach module's own "source unavailable", never a 500.
        assert_eq!(r.status, 503, "{state}: {}", r.show());
        assert_eq!(r.code(), "service_unavailable", "{state}: {}", r.show());
        assert!(w.fake.sent_messages().is_empty());
        assert_eq!(w.rows().await, 0);
    }
}

#[tokio::test]
async fn an_unreadable_source_is_404_and_a_readable_one_is_stored() {
    let w = world().await;
    // A meeting nobody has: not found, nothing sent.
    let mut b = body();
    b["source_ref"] = json!({"kind": "meeting", "ref": "M-999"});
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 404, "{}", r.show());
    assert_eq!(w.rows().await, 0);

    // A CRM company Tom may read.
    let (status, company, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "POST",
            "/api/v1/companies",
            Some(&json!({"name": "Acme Example"})),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{company}");
    let company_key = company["key"].as_str().unwrap().to_owned();
    let mut b = body();
    b["source_ref"] = json!({"kind": "crm_company", "ref": company_key});
    b["subject_refs"] = json!([company_key]);
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(
        r.body["source_ref"],
        json!({"kind": "crm_company", "ref": company_key})
    );
    assert_eq!(r.body["subject_refs"], json!([company_key]));
    assert_eq!(w.fake.sent_messages().len(), 1);

    // A subject key that does not exist is 404 too.
    let mut b = body();
    b["subject_refs"] = json!(["P-999"]);
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 404, "{}", r.show());
}

#[tokio::test]
async fn the_kill_switch_answers_503_mail_disabled() {
    let w = world().await;
    set_enabled(&w, false).await;
    let r = w.send(&w.api.tom, &key(), &body()).await;
    assert_eq!(r.status, 503, "{}", r.show());
    assert_eq!(r.reason(), "mail_disabled");
    let list = w.get(&w.api.tom, MESSAGES, MESSAGES).await;
    assert_eq!((list.status, list.reason()), (503, "mail_disabled"));
    assert!(w.fake.sent_messages().is_empty());
    set_enabled(&w, true).await;
    assert_eq!(w.send(&w.api.tom, &key(), &body()).await.status, 201);
}

pub async fn set_enabled(w: &crate::api_outreach::client::World, on: bool) {
    let value = json!({"all": on, "groups": [], "users": [], "percentage": 0});
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
         VALUES ('outreach.enabled', $1, 1, $2, $3)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
            version = settings.value.version + 1",
    )
    .bind(value)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .bind(wrapt_core::time::Clock::now(&*w.api.t.clock))
    .execute(w.api.t.test.admin())
    .await
    .unwrap();
    w.api.t.app.platform.settings.load().await.unwrap();
}

/// A reader who may see a Loop run's metadata but whose content is restricted
/// (`content_restricted`) may not send a mail from that run. Not found, nothing sent, nothing
/// stored; a run whose content the reader may read is a valid source.
#[tokio::test]
async fn a_content_restricted_loop_run_is_not_a_mail_source() {
    let w = world().await;
    let admin = w.api.t.test.admin();
    let (status, made, _) = w
        .api
        .call_with(
            Some(&w.api.tom),
            "POST",
            "/api/v1/loops",
            Some(&json!({
                "name": "Partner digest",
                "definition": {"instructions": "Write the partner digest."}
            })),
            &[],
        )
        .await;
    assert_eq!(status, 201, "{made}");
    let loop_key = made["loop"]["key"].as_str().unwrap().to_owned();
    let loop_id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM loops.loop WHERE number = $1")
        .bind(loop_key.trim_start_matches("L-").parse::<i64>().unwrap())
        .fetch_one(admin)
        .await
        .unwrap();
    let version: uuid::Uuid =
        sqlx::query_scalar("SELECT id FROM loops.loop_version WHERE loop_id = $1 LIMIT 1")
            .bind(loop_id)
            .fetch_one(admin)
            .await
            .unwrap();
    let now = wrapt_core::time::Clock::now(&*w.api.t.clock);
    // Run 1: content visible only to Maya (Tom, the loop's owner, sees the metadata).
    // Run 2: no content ACL, so every reader of the loop may read the content.
    for (number, acl) in [
        (1_i32, vec![MAYA.as_uuid()]),
        (2_i32, Vec::<uuid::Uuid>::new()),
    ] {
        sqlx::query(
            "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key,
                 status, queued_at, finished_at, summary, result, requested_by, content_acl, project_id)
             VALUES ($1, $2, $3, $4, 'manual', $5, 'succeeded', $6, $6, 'Found two partners',
                 $7, $8, $9, '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(uuid::Uuid::now_v7())
        .bind(loop_id)
        .bind(version)
        .bind(number)
        .bind(format!("run-{number}"))
        .bind(now)
        .bind(json!({"partners": 2}))
        .bind(MAYA.as_uuid())
        .bind(acl)
        .execute(admin)
        .await
        .unwrap();
    }

    let mut b = body();
    b["source_ref"] = json!({"kind": "loop_run", "ref": format!("{loop_key}/run-1")});
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 404, "{}", r.show());
    assert_eq!(w.rows().await, 0, "nothing is stored");
    assert!(w.fake.sent_messages().is_empty(), "nothing is sent");

    // The control: the same loop's run Tom may read in full is accepted.
    let mut b = body();
    b["source_ref"] = json!({"kind": "loop_run", "ref": format!("{loop_key}/run-2")});
    let r = w.send(&w.api.tom, &key(), &b).await;
    assert_eq!(r.status, 201, "{}", r.show());
    assert_eq!(w.fake.sent_messages().len(), 1);
}
