//! The partner history entry `mail_sent` (ML1b T5, plan Task 14): written by Outreach through the
//! `PartnerMailLog` port, once per receipt, with the sender and no subject, visible to whoever
//! may read the campaign.

use serde_json::json;
use sqlx::Row;
use std::sync::Arc;
use uuid::Uuid;
use wrapt_campaigns_api::{Campaign, CampaignsError, Partner, PartnerEventKind, PartnerMailLog};
use wrapt_core::principal::Principal;
use wrapt_core::{Clock, Ctx};

use crate::support::{Fx, cmd, create, member, user};

fn log(fx: &Fx) -> Arc<dyn PartnerMailLog> {
    wrapt_campaigns::partner_mail_log(fx.deps.clone())
}

fn system(fx: &Fx) -> Ctx {
    Ctx::system("outreach.mail_log", fx.clock.clone())
}

async fn setup(visibility: &str) -> (Fx, Principal, Campaign, Partner) {
    let fx = Fx::new().await;
    fx.people.person("P-1", "Maya Fictional");
    fx.keys.person("P-1");
    let owner = member(1);
    let c = fx
        .service
        .create(
            &fx.cx(owner.clone()),
            create(json!({"name": "Partner outreach", "visibility": visibility})),
        )
        .await
        .unwrap();
    let p = fx
        .partners
        .create_partner(
            &fx.cx(owner.clone()),
            &c.key,
            cmd(json!({"person_key": "P-1", "outlet": "Fictional Blog"})),
        )
        .await
        .unwrap();
    (fx, owner, c, p)
}

#[test]
fn the_kind_round_trips_on_the_wire() {
    assert_eq!(PartnerEventKind::MailSent.as_str(), "mail_sent");
    assert_eq!(
        PartnerEventKind::parse("mail_sent"),
        Some(PartnerEventKind::MailSent)
    );
}

#[tokio::test]
async fn a_mail_is_written_once_per_receipt_with_the_sender_and_no_subject() {
    let (fx, owner, c, p) = setup("org").await;
    let receipt = Uuid::now_v7();
    let at = fx.clock.now();
    let log = log(&fx);
    assert!(
        log.record(&system(&fx), p.id, user(1), at, receipt)
            .await
            .unwrap()
    );
    // A replay writes nothing.
    assert!(
        !log.record(&system(&fx), p.id, user(1), at, receipt)
            .await
            .unwrap()
    );
    let d = fx
        .partners
        .partner(&fx.cx(owner.clone()), &c.key, p.id)
        .await
        .unwrap();
    let mails: Vec<_> = d
        .events
        .iter()
        .filter(|e| e.kind == PartnerEventKind::MailSent)
        .collect();
    assert_eq!(mails.len(), 1, "{:?}", d.events);
    assert_eq!(mails[0].detail, "Mail sent by Fictional person");
    assert_eq!(mails[0].actor.id, user(1));
    assert!(!mails[0].by_agent);
    // Another receipt is another entry.
    assert!(
        log.record(&system(&fx), p.id, user(1), at, Uuid::now_v7())
            .await
            .unwrap()
    );
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.partner_event WHERE kind = 'mail_sent'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 2);
}

#[tokio::test]
async fn an_unknown_partner_writes_nothing() {
    let (fx, _, _, _) = setup("org").await;
    let wrote = log(&fx)
        .record(
            &system(&fx),
            Uuid::now_v7(),
            user(1),
            fx.clock.now(),
            Uuid::now_v7(),
        )
        .await
        .unwrap();
    assert!(!wrote);
}

#[tokio::test]
async fn the_check_admits_mail_sent_and_still_refuses_other_kinds() {
    let (fx, _, _, p) = setup("org").await;
    let insert = |kind: &'static str| {
        let pool = fx.test.admin().clone();
        async move {
            sqlx::query(
                "INSERT INTO campaigns.partner_event (id, partner_id, at, actor_id, kind, detail) \
                 VALUES ($1, $2, now(), $3, $4, '')",
            )
            .bind(Uuid::now_v7())
            .bind(p.id)
            .bind(user(1).as_uuid())
            .bind(kind)
            .execute(&pool)
            .await
        }
    };
    insert("mail_sent").await.unwrap();
    assert!(insert("mail").await.is_err());
    let row = sqlx::query(
        "SELECT pg_get_constraintdef(oid) AS def FROM pg_constraint \
         WHERE conrelid = 'campaigns.partner_event'::regclass AND contype = 'c' \
         AND pg_get_constraintdef(oid) LIKE '%mail_sent%'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    let def: String = row.get("def");
    assert!(def.contains("'merged'"), "{def}");
}

#[tokio::test]
async fn the_entry_shows_in_the_history_to_campaign_viewers_only() {
    let (fx, owner, c, p) = setup("restricted").await;
    log(&fx)
        .record(&system(&fx), p.id, user(2), fx.clock.now(), Uuid::now_v7())
        .await
        .unwrap();
    let seen = fx
        .partners
        .partner(&fx.cx(owner), &c.key, p.id)
        .await
        .unwrap();
    assert!(
        seen.events
            .iter()
            .any(|e| e.kind == PartnerEventKind::MailSent)
    );
    // The sender is not on the restricted campaign: the history is not theirs to read.
    let outsider = fx.cx(member(2));
    assert_eq!(
        fx.partners
            .partner(&outsider, &c.key, p.id)
            .await
            .unwrap_err(),
        CampaignsError::NotFound
    );
}
