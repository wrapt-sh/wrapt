//! An agent's mail draft through the real review endpoints (ML1b T3): approval sends from the
//! approver's Gmail once, under the apply ledger; a missing mail grant is a 409 that leaves the
//! proposal pending; edits are the on-behalf-of person's; a lost answer settles as uncertain and
//! is never retried; a rejected proposal closes its draft. Google is the fake on loopback.

use jiff::SignedDuration;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_integrations_google::fake::GmailFailure;
use wrapt_jobs::JobDraft;
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

use crate::api_outreach::client::{Reply, World, bare, enable_email, world};
use crate::support::integrations::Session;
use crate::support::{MAYA, TOM};

const PROPOSALS: &str = "/api/v1/review/proposals";

struct Filed {
    key: String,
    version: i64,
    draft: Uuid,
}

impl World {
    /// A draft for `owner` and the `outreach.send` proposal for it, filed by the owner.
    async fn file(&self, owner: &Session, owner_id: UserId, reviewers: &[UserId]) -> Filed {
        let p = &self.api.t.app.platform;
        let cx = wrapt_core::Ctx::system("outreach.tests", p.clock.clone());
        let (draft, md) = wrapt_outreach::testkit::drafts::seed(
            &p.db,
            &p.graph,
            &cx,
            &wrapt_outreach::testkit::drafts::Seed {
                on_behalf_of: owner_id.as_uuid(),
                to: &["ana@acme.example"],
                subject: "Hello from the example team",
                body: "Hi Ana, a short note.",
                readers: &[MAYA.as_uuid()],
            },
        )
        .await
        .unwrap();
        let body = json!({
            "kind": "outreach.send",
            "target_ref": md,
            "payload": {
                "to": ["ana@acme.example"],
                "cc": [],
                "subject": "Hello from the example team",
                "text": "Hi Ana, a short note.",
                "source_ref": null,
                "subject_refs": [],
                "on_behalf_of": owner_id.as_uuid(),
            },
            "rationale_md": "A short introduction.",
            "reviewers": reviewers.iter().map(wrapt_core::id::UserId::as_uuid).collect::<Vec<_>>(),
            "idempotency_key": Uuid::now_v7().to_string(),
        });
        let (status, value, _) = self
            .api
            .call_with(Some(owner), "POST", PROPOSALS, Some(&body), &[])
            .await;
        assert_eq!(status, 201, "{value}");
        let key = value["key"].as_str().unwrap().to_owned();
        wrapt_outreach::testkit::drafts::set_proposal(&p.db, &cx, draft, &key)
            .await
            .unwrap();
        Filed {
            key,
            version: value["version"].as_i64().unwrap(),
            draft,
        }
    }

    pub(crate) async fn decide(
        &self,
        who: &Session,
        key: &str,
        action: &str,
        body: Value,
        version: i64,
    ) -> Reply {
        let tag = format!("\"{version}\"");
        let (status, value, _) = self
            .api
            .call_with(
                Some(who),
                "POST",
                &format!("{PROPOSALS}/{key}:{action}"),
                Some(&body),
                &[("If-Match", tag.as_str())],
            )
            .await;
        Reply {
            status,
            body: value,
        }
    }

    pub(crate) async fn proposal(&self, who: &Session, key: &str) -> Value {
        let (status, _, value) = self
            .api
            .call(Some(who), "GET", &format!("{PROPOSALS}/{key}"), None)
            .await;
        assert_eq!(status, 200, "{value}");
        value
    }

    pub(crate) async fn draft_row(&self, id: Uuid) -> (String, Option<String>) {
        sqlx::query_as("SELECT status, body_md FROM outreach.draft WHERE id = $1")
            .bind(id)
            .fetch_one(self.api.t.test.admin())
            .await
            .unwrap()
    }

    async fn run(&self, kind: &str) {
        let t = &self.api.t;
        let cx = wrapt_core::Ctx::system("outreach.tests", t.app.platform.clock.clone());
        let mut tx = wrapt_db::Tx::begin(&t.app.platform.db, wrapt_outreach::SCHEMA, &cx)
            .await
            .unwrap();
        t.app
            .platform
            .late_jobs
            .get()
            .unwrap()
            .enqueue(&mut tx, JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        drain_until_idle(&t.app.jobs, t.test.db(), DrainOptions::new())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn an_approval_sends_once_from_the_approvers_gmail_and_closes_the_draft() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    let r = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "applied");
    let sent = w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(sent[0].raw.contains("Subject: Hello from the example team"));
    assert!(sent[0].raw.contains("ana@acme.example"));
    assert_eq!(w.draft_row(f.draft).await, ("sent".to_owned(), None));
    let (status, key, proposal): (String, String, Option<String>) =
        sqlx::query_as("SELECT status, idempotency_key, proposal_ref FROM outreach.send_request")
            .fetch_one(w.api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "sent");
    assert!(key.starts_with("proposal:"), "{key}");
    assert_eq!(proposal.as_deref(), Some(f.key.as_str()));
    // Approving again is refused and calls nothing.
    let again = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert!(
        again.status == 409 || again.status == 412,
        "{}",
        again.show()
    );
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn without_the_mail_grant_approval_is_409_and_pending_until_email_is_enabled() {
    let w = bare().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    let r = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.code(), "conflict");
    assert_eq!(r.reason(), "mail_not_enabled");
    assert_eq!(w.proposal(&w.api.tom, &f.key).await["state"], "pending");
    assert!(w.fake.sent_messages().is_empty());
    assert_eq!(w.draft_row(f.draft).await.0, "proposed");
    // Enable email, then the same version approves and sends.
    enable_email(&w, &w.api.tom).await;
    let r = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "applied");
    assert_eq!(w.fake.sent_messages().len(), 1);
}

#[tokio::test]
async fn only_the_on_behalf_of_person_edits_and_the_edit_is_what_is_sent() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[TOM, MAYA]).await;
    let edits = json!({"edits": {"subject": "A better subject", "text": "Edited body"}});
    // Maya may review but may not edit Tom's message.
    let r = w
        .decide(&w.api.maya, &f.key, "approve", edits.clone(), f.version)
        .await;
    assert_eq!(r.status, 403, "{}", r.show());
    assert_eq!(r.reason(), "edit_not_allowed");
    assert!(w.fake.sent_messages().is_empty());
    // A bad edit is refused and nothing is sent.
    let r = w
        .decide(
            &w.api.tom,
            &f.key,
            "approve",
            json!({"edits": {"to": ["not an address"]}}),
            f.version,
        )
        .await;
    assert_eq!(
        r.status,
        422,
        "{} {}",
        r.show(),
        w.proposal(&w.api.tom, &f.key).await
    );
    let r = w
        .decide(
            &w.api.tom,
            &f.key,
            "approve",
            json!({"edits": {"on_behalf_of": "x"}}),
            f.version,
        )
        .await;
    assert!(r.status == 403 || r.status == 422, "{}", r.show());
    assert!(w.fake.sent_messages().is_empty());
    // The owner's edit changes the mail.
    let r = w
        .decide(&w.api.tom, &f.key, "approve", edits, f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let sent = w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].raw.contains("Subject: A better subject"),
        "{}",
        sent[0].raw
    );
}

#[tokio::test]
async fn another_reviewer_approves_and_the_mail_goes_from_their_gmail() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[MAYA]).await;
    let r = w
        .decide(&w.api.maya, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    let sent = w.fake.sent_messages();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0].raw.contains("maya.sender@wrapt.example"),
        "{}",
        sent[0].raw
    );
}

#[tokio::test]
async fn a_lost_answer_settles_as_uncertain_and_retry_is_refused() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    w.fake.lose_response_next_send();
    let r = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "approved", "the shell cannot tell yet");
    assert_eq!(w.fake.sent_messages().len(), 1);
    // Past the lease the reconciler settles: Uncertain, so the proposal fails as outcome_unknown.
    w.api.t.clock.advance(SignedDuration::from_secs(180));
    w.run("review.reconcile").await;
    let p = w.proposal(&w.api.tom, &f.key).await;
    assert_eq!(p["state"], "failed", "{p}");
    assert_eq!(p["error"]["code"], "outcome_unknown", "{p}");
    let version = p["version"].as_i64().unwrap();
    let r = w
        .decide(&w.api.tom, &f.key, "retry", json!({}), version)
        .await;
    assert_eq!(r.status, 409, "{}", r.show());
    assert_eq!(r.reason(), "retry_refused");
    // Another pass changes nothing and never calls Gmail again.
    w.api.t.clock.advance(SignedDuration::from_secs(180));
    w.run("review.reconcile").await;
    assert_eq!(w.fake.sent_messages().len(), 1);
    let code: Option<String> = sqlx::query_scalar("SELECT error_code FROM outreach.send_request")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(code.as_deref(), Some("unknown_outcome"));
    assert_eq!(w.draft_row(f.draft).await.0, "proposed");
}

#[tokio::test]
async fn a_certain_provider_failure_is_retried_into_one_message() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    w.fake.fail_next_send(GmailFailure::Server);
    let r = w
        .decide(&w.api.tom, &f.key, "approve", json!({}), f.version)
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "failed", "{}", r.show());
    assert!(w.fake.sent_messages().is_empty());
    let code: Option<String> = sqlx::query_scalar("SELECT error_code FROM outreach.send_request")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(code.as_deref(), Some("transient"));
    let r = w
        .decide(
            &w.api.tom,
            &f.key,
            "retry",
            json!({}),
            r.body["version"].as_i64().unwrap(),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    assert_eq!(r.body["state"], "applied", "{}", r.show());
    assert_eq!(w.fake.sent_messages().len(), 1);
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM outreach.send_request")
        .fetch_one(w.api.t.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 1, "the retry reuses the claim");
}

#[tokio::test]
async fn the_review_diff_shows_the_viewers_sender_or_none() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[MAYA]).await;
    let p = w.proposal(&w.api.tom, &f.key).await;
    assert_eq!(p["diff"]["class"], "outbound_action", "{p}");
    assert_eq!(p["diff"]["sender"]["address"], w.tom_email, "{p}");
    assert_eq!(p["diff"]["subject"], "Hello from the example team");
    // A reviewer whose email is not enabled sees no sender.
    let w = bare().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    let p = w.proposal(&w.api.tom, &f.key).await;
    assert!(p["diff"].get("sender").is_none_or(Value::is_null), "{p}");
}

#[tokio::test]
async fn a_rejected_proposal_closes_its_draft_and_clears_the_body() {
    let w = world().await;
    let f = w.file(&w.api.tom, TOM, &[]).await;
    let r = w
        .decide(
            &w.api.tom,
            &f.key,
            "reject",
            json!({"reason_code": "other"}),
            f.version,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    wrapt_testkit::events::drain(&w.api.t.app.platform.events, w.api.t.test.db())
        .await
        .unwrap();
    assert_eq!(w.draft_row(f.draft).await, ("rejected".to_owned(), None));
    assert!(w.fake.sent_messages().is_empty());
}
