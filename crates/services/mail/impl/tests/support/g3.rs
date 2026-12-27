//! Fixtures for the G3 service and real-worker tests.
#![allow(dead_code, clippy::unwrap_used)]

use std::{sync::Arc, time::Duration};

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::{
    Actor, Ctx,
    id::GrantId,
    principal::{Principal, PrincipalKind, Role},
    time::{Clock, ManualClock, Timestamp},
};
use wrapt_db::{Db, Tx};
use wrapt_jobs::{Generation, JobDraft, JobId, Jobs, JobsBuilder};
use wrapt_mail::{
    Mail, MailConfig, SCHEMA, SmtpConfig, SmtpStatus, TlsMode, Transport, TransportError,
    TransportKind, TransportReceipt, purge_job, purge_schedule, queue_spec, send_job,
};
use wrapt_mail_api::{EmailId, EmailMessage, Html, Mailbox, codes};
use wrapt_testkit::{
    TestDb,
    jobs::{DrainOptions, DrainReport, drain_until_idle},
    manual_clock, user_ctx,
};

pub fn config() -> MailConfig {
    MailConfig {
        transport: TransportKind::Smtp,
        from: Some("Wrapt <wrapt@wrapt.example>".to_owned()),
        retention_days: 90,
        smtp: Some(SmtpConfig {
            host: "127.0.0.1".to_owned(),
            port: 1025,
            tls: TlsMode::None,
            username: None,
            password: None,
            timeout_secs: 20,
        }),
        ses: None,
    }
}

pub fn message(key: &str) -> EmailMessage {
    EmailMessage::new(
        Mailbox::new("maya@wrapt.example", Some("Maya Example")).unwrap(),
        "Wrapt test email".to_owned(),
        "Hello from Wrapt.".to_owned(),
        Some(Html::trusted("<p>Hello from Wrapt.</p>")),
        "mail.test".to_owned(),
        key.to_owned(),
    )
    .unwrap()
}

pub fn accepted() -> Result<TransportReceipt, TransportError> {
    Ok(TransportReceipt {
        provider_message_id: Some("ABC123".to_owned()),
    })
}

pub fn transient() -> Result<TransportReceipt, TransportError> {
    Err(TransportError::Transient {
        code: codes::SMTP_TRANSIENT,
        smtp_status: SmtpStatus::new(450, Some((4, 2, 1))),
    })
}

pub fn permanent() -> Result<TransportReceipt, TransportError> {
    Err(TransportError::Permanent {
        code: codes::SMTP_REJECTED,
        smtp_status: SmtpStatus::new(550, Some((5, 1, 1))),
    })
}

pub struct Env {
    pub test: TestDb,
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub cx: Ctx,
    pub mail: Mail,
    pub jobs: Jobs,
}

pub fn builder(mail: &Mail, clock: Arc<ManualClock>) -> JobsBuilder {
    let (spec, handler) = send_job(mail.core());
    let (purge, purge_handler) = purge_job(mail.core());
    Jobs::builder(clock)
        .queue(queue_spec())
        .job_kind(spec, handler)
        .job_kind(purge, purge_handler)
        .schedule(purge_schedule())
}

pub async fn env(transport: Arc<dyn Transport>) -> Env {
    let test = TestDb::new().await.unwrap();
    let db = test.db().with_statement_timeout(Duration::from_secs(60));
    let clock = manual_clock();
    let cx = user_ctx(clock.clone());
    let mail = Mail::new(db.clone(), clock.clone(), config(), Some(transport)).unwrap();
    let jobs = builder(&mail, clock.clone()).build().unwrap();
    sync(&jobs, &db, &clock).await;
    mail.bind_jobs(&jobs);
    Env {
        test,
        db,
        clock,
        cx,
        mail,
        jobs,
    }
}

pub async fn sync(jobs: &Jobs, db: &Db, clock: &Arc<ManualClock>) {
    jobs.sync(db, &Ctx::system("test.mail", clock.clone()), Generation(1))
        .await
        .unwrap();
}

pub async fn drain(env: &Env) -> DrainReport {
    drain_until_idle(
        &env.jobs,
        &env.db,
        DrainOptions::new().with_clock(env.clock.clone()),
    )
    .await
    .unwrap()
}

pub async fn once(env: &Env) -> DrainReport {
    drain_until_idle(&env.jobs, &env.db, DrainOptions::new())
        .await
        .unwrap()
}

pub async fn draft(env: &Env, kind: &str, args: serde_json::Value) -> JobId {
    let mut tx = Tx::begin(&env.db, SCHEMA, &env.cx).await.unwrap();
    let id = env
        .jobs
        .enqueue(&mut tx, JobDraft::new(kind, &args))
        .await
        .unwrap()
        .id();
    tx.commit().await.unwrap();
    id
}

pub async fn duplicate(env: &Env, id: EmailId) -> JobId {
    draft(env, "mail.send", json!({"message_id": id})).await
}

#[derive(Debug)]
pub struct RowState {
    pub status: String,
    pub attempts: i32,
    pub subject: Option<String>,
    pub text: Option<String>,
    pub html: Option<String>,
    pub lease: Option<Timestamp>,
    pub error: Option<String>,
    pub smtp: Option<String>,
    pub provider: Option<String>,
    pub recipient: String,
    pub name: Option<String>,
    pub requester_kind: String,
    pub requester: Uuid,
    pub correlation: Uuid,
    pub created: Timestamp,
    pub updated: Timestamp,
    pub finished: Option<Timestamp>,
}

pub async fn row(test: &TestDb, id: EmailId) -> RowState {
    let r = sqlx::query("SELECT * FROM mail.message WHERE id = $1")
        .bind(id.as_uuid())
        .fetch_one(test.admin())
        .await
        .unwrap();
    RowState {
        status: r.get("status"),
        attempts: r.get("attempts"),
        subject: r.get("subject"),
        text: r.get("body_text"),
        html: r.get("body_html"),
        lease: r.get("lease_until"),
        error: r.get("last_error_code"),
        smtp: r.get("last_smtp_status"),
        provider: r.get("provider_message_id"),
        recipient: r.get("recipient"),
        name: r.get("recipient_name"),
        requester_kind: r.get("requested_by_kind"),
        requester: r.get("requested_by_user_id"),
        correlation: r.get("correlation_id"),
        created: r.get("created_at"),
        updated: r.get("updated_at"),
        finished: r.get("finished_at"),
    }
}

pub fn assert_cleared(row: &RowState) {
    assert!(
        row.subject.is_none() && row.text.is_none() && row.html.is_none(),
        "{row:?}"
    );
    assert!(row.lease.is_none());
    assert!(row.finished.is_some());
}

pub async fn count(test: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM mail.message")
        .fetch_one(test.admin())
        .await
        .unwrap()
}

pub fn agent(cx: &Ctx) -> Ctx {
    let actor = serde_json::from_value::<Actor>(json!({
        "type": "agent", "user_id": cx.actor().user_id(),
        "agent": {"kind": "thread", "ref": "TH-1", "grant_id": GrantId::new(), "provider": "codex"}
    }))
    .unwrap();
    Ctx::builder(
        actor,
        Principal::new(cx.actor().user_id(), Role::Member, PrincipalKind::Agent),
        cx.clock().clone(),
    )
    .build()
    .unwrap()
}

pub fn plus(now: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

pub fn advance(clock: &ManualClock, secs: i64) {
    clock.advance(jiff::SignedDuration::from_secs(secs));
}

pub async fn age(test: &TestDb, id: EmailId, at: Timestamp) {
    sqlx::query("UPDATE mail.message SET updated_at = $2, finished_at = CASE WHEN finished_at IS NOT NULL THEN $2 END WHERE id = $1")
        .bind(id.as_uuid()).bind(at).execute(test.admin()).await.unwrap();
}

pub fn now(env: &Env) -> Timestamp {
    env.clock.now()
}
