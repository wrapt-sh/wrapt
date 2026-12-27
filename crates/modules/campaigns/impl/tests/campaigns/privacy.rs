//! The C15 handler (amendment A8): a person's name and email leave the descriptions, notes,
//! history, verdicts and evidence; their lead links are deleted, retracted ones too; a second
//! run reports zeros; a campaign under legal hold keeps everything and is reported `Retained`.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_campaigns::CampaignsPrivacy;
use wrapt_campaigns_api::SetGoal;
use wrapt_core::time::Clock;
use wrapt_privacy_api::{
    EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers, SubjectKind,
};

use crate::support::{Fx, cmd, member};

const NAME: &str = "Jane Rowan";
const EMAIL: &str = "jane.rowan@orchard.example";

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.names = vec![NAME.to_owned()];
    s.emails = vec![EMAIL.to_owned()];
    s.person_refs = vec!["P-7".to_owned()];
    s
}

fn pcx(fx: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("campaigns", fx.clock.clone(), holds, None)
}

fn doc(text: &str) -> Value {
    json!({"type": "doc", "content": [{"type": "paragraph", "content": [{"type": "text", "text": text}]}]})
}

/// A campaign whose every owned text store names the subject.
async fn fixture(fx: &Fx, name: &str) -> (wrapt_campaigns_api::Campaign, Uuid) {
    let owner = member(1);
    let cx = fx.cx(owner.clone());
    let c = fx
        .service
        .create(
            &cx,
            crate::support::create(json!({
                "name": name, "audience": format!("Readers of {NAME}"),
                "description": doc(&format!("Interview with {NAME} ({EMAIL})")),
            })),
        )
        .await
        .unwrap();
    let goal: SetGoal = cmd(json!({
        "metric_key": "MET-1", "target": 10.0, "due_date": "2026-12-20",
        "reason": format!("Asked by {NAME}"), "secondary": [{"label": format!("{EMAIL} follow-ups")}]
    }));
    fx.service
        .set_goal(&cx, &c.key, goal, None)
        .await
        .unwrap()
        .applied()
        .unwrap();
    let entry = fx
        .service
        .add_spend(
            &cx,
            &c.key,
            cmd(
                json!({"date": "2026-11-02", "amount": {"amount_minor": 5000, "currency": "USD"},
                "note": format!("Dinner with {NAME}")}),
            ),
        )
        .await
        .unwrap();
    // An edit puts the first note into the entry's history.
    fx.service
        .edit_spend(
            &cx,
            &c.key,
            entry.id,
            cmd(json!({"note": format!("Dinner with {EMAIL}")})),
            None,
        )
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM campaigns.campaign WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE campaigns.campaign SET verdict = $2, stop_note = $3, paused_note = $4 WHERE id = $1",
    )
    .bind(id)
    .bind(json!({"met": true, "decision": "scale", "learn": format!("{NAME} was the draw"),
        "corrections": [{"reason": format!("{EMAIL} corrected it"), "was": "Old learning"}],
        "by": Uuid::nil(), "at": "2026-11-20T10:00:00Z"}))
    .bind(format!("Stopped after {NAME} left"))
    .bind(format!("Paused for {NAME}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.readout (id, campaign_id, window_key, kind, taken_at, text, author_id, created_at, base_date) \
         VALUES ($1, $2, 'launch_30', 'human', now(), $3, $4, now(), '2026-11-01')",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .bind(doc(&format!("{NAME} reported back")))
    .bind(crate::support::user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    for (n, basis, retracted) in [
        (7_i64, "touch", false),
        (7, "manual", true),
        (8, "touch", false),
    ] {
        sqlx::query(
            "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, evidence, created_at, retracted_at) \
             VALUES ($1, $2, $3, $4, $5, now(), CASE WHEN $6 THEN now() END)",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(format!("P-{n}"))
        .bind(basis)
        .bind(json!({"note": format!("Met {NAME} at {EMAIL}")}))
        .bind(retracted)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO campaigns.self_report_alias (answer, campaign_id, created_by, created_at) VALUES ($1, $2, $3, now())")
        .bind(format!("podcast with {NAME}"))
        .bind(id)
        .bind(crate::support::user(1).as_uuid())
        .execute(fx.test.admin())
        .await
        .unwrap();
    (c, id)
}

/// Every owned text of a campaign in one string.
async fn texts(fx: &Fx, id: Uuid) -> String {
    let rows = sqlx::query(
        "SELECT concat_ws(' ', c.audience, c.description::text, c.verdict::text, c.stop_note, c.paused_note, \
            (SELECT string_agg(concat_ws(' ', g.reason, g.secondary::text), ' ') FROM campaigns.goal g WHERE g.campaign_id = c.id), \
            (SELECT string_agg(concat_ws(' ', s.note, s.history::text), ' ') FROM campaigns.spend_entry s WHERE s.campaign_id = c.id), \
            (SELECT string_agg(r.text::text, ' ') FROM campaigns.readout r WHERE r.campaign_id = c.id), \
            (SELECT string_agg(l.evidence::text, ' ') FROM campaigns.lead_link l WHERE l.campaign_id = c.id), \
            (SELECT string_agg(a.answer, ' ') FROM campaigns.self_report_alias a WHERE a.campaign_id = c.id)) AS t \
         FROM campaigns.campaign c WHERE c.id = $1",
    )
    .bind(id)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    rows.get("t")
}

async fn lead_links(fx: &Fx, id: Uuid, person: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM campaigns.lead_link WHERE campaign_id = $1 AND person_key = $2",
    )
    .bind(id)
    .bind(person)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn erasure_removes_the_person_from_every_owned_text_and_their_lead_links() {
    let fx = Fx::new().await;
    let (_, id) = fixture(&fx, "Orchard interviews").await;
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cx = pcx(&fx, LegalHolds::empty());
    assert!(texts(&fx, id).await.contains(NAME));

    // Find sees what erase will touch.
    let found = handler.find(&cx, &subject()).await.unwrap();
    let count = |store: &str, relation: &str| {
        found
            .iter()
            .find(|f| f.store == store && f.relation == relation)
            .map_or(0, |f| f.count)
    };
    assert_eq!(count("campaigns.lead_link", "person"), 2, "{found:?}");
    assert_eq!(count("campaigns.campaign", "text"), 1);
    assert_eq!(count("campaigns.spend_entry", "text"), 1);
    assert_eq!(count("campaigns.self_report_alias", "text"), 1);

    let before_version: i64 =
        sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let report = handler
        .erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(report.total_changed() > 0);
    let after = texts(&fx, id).await;
    assert!(!after.contains(NAME) && !after.contains(EMAIL), "{after}");
    assert!(after.contains("[erased]"), "the sentences stay: {after}");
    // The subject's lead links are gone, retracted one included; another person's stays, with
    // the subject redacted from its evidence.
    assert_eq!(lead_links(&fx, id, "P-7").await, 0);
    assert_eq!(lead_links(&fx, id, "P-8").await, 1);
    // Redaction advanced the campaign's version (an older If-Match fails) and emitted nothing.
    let version: i64 = sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(version, before_version + 1);
    assert_eq!(fx.event_count("campaigns.campaign.updated").await, 0);

    // A second run finds nothing to do.
    let again = handler
        .erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!(
        (again.total_changed(), again.total_retained()),
        (0, 0),
        "{again:?}"
    );
    assert!(
        handler
            .find(&cx, &subject())
            .await
            .unwrap()
            .iter()
            .all(|f| f.relation != "text" && f.relation != "person")
    );
}

#[tokio::test]
async fn a_campaign_under_legal_hold_keeps_its_text_and_is_reported_retained() {
    let fx = Fx::new().await;
    let (_, free) = fixture(&fx, "Free campaign").await;
    let (_, held) = fixture(&fx, "Held campaign").await;
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cx = pcx(&fx, LegalHolds::new([held]));
    let report = handler
        .erase(&cx, &subject(), EraseMode::Delete)
        .await
        .unwrap();
    assert!(!texts(&fx, free).await.contains(NAME));
    let kept = texts(&fx, held).await;
    assert!(kept.contains(NAME) && kept.contains(EMAIL), "{kept}");
    assert_eq!(lead_links(&fx, held, "P-7").await, 2);
    assert_eq!(lead_links(&fx, free, "P-7").await, 0);
    assert!(
        report
            .entries
            .iter()
            .any(|e| matches!(e.action, EraseAction::Retained { .. })
                && e.store == "campaigns.lead_link"
                && e.count >= 2),
        "{report:?}"
    );
    assert!(report.total_retained() > 0);
}

#[tokio::test]
async fn export_carries_each_row_with_its_campaigns_acl() {
    let fx = Fx::new().await;
    let (c, id) = fixture(&fx, "Exported").await;
    let handler = CampaignsPrivacy::new(&fx.deps);
    let bundle = handler
        .export(&pcx(&fx, LegalHolds::empty()), &subject())
        .await
        .unwrap();
    let leads = bundle
        .sections
        .iter()
        .find(|s| s.store == "campaigns.lead_link")
        .unwrap();
    // The two links of P-7 and the evidence of P-8's link that names the subject.
    assert_eq!(leads.rows.len(), 3);
    assert_eq!(
        leads
            .rows
            .iter()
            .filter(|r| r.data["person"] == "P-7")
            .count(),
        2
    );
    assert_eq!(
        leads
            .rows
            .iter()
            .filter(|r| r.data["relation"] == "text")
            .count(),
        1
    );
    assert!(
        leads
            .rows
            .iter()
            .filter(|r| r.data["person"] == "P-7")
            .all(|r| r.data["campaign"] == c.key.as_str())
    );
    assert!(
        leads
            .rows
            .iter()
            .all(|r| r.acl.as_ref().is_some_and(|a| a.entity_id == Some(id)))
    );
    assert!(
        bundle
            .sections
            .iter()
            .any(|s| s.store == "campaigns.spend_entry")
    );
    // Nothing for a stranger.
    let mut other = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    other.names = vec!["Nobody Atall".to_owned()];
    other.person_refs = vec!["P-99".to_owned()];
    let none = handler
        .export(&pcx(&fx, LegalHolds::empty()), &other)
        .await
        .unwrap();
    assert_eq!(none.row_count(), 0);
}

#[tokio::test]
async fn the_agent_audit_expires_after_90_days_unless_its_campaign_is_held() {
    let fx = Fx::new().await;
    let ago = |days: i64| {
        wrapt_core::time::Timestamp::from_jiff(
            fx.clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_secs(86_400 * days))
                .unwrap(),
        )
    };
    let a = fx.draft(&member(1), "Audited").await;
    let b = fx.draft(&member(1), "Audited and held").await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM campaigns.campaign ORDER BY number")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    let _ = (&a, &b);
    for (campaign, age_days) in [
        (Some(ids[0]), 100),
        (Some(ids[1]), 100),
        (None, 100),
        (Some(ids[0]), 10),
    ] {
        sqlx::query(
            "INSERT INTO campaigns.agent_action (id, campaign_id, action, outcome, actor, created_at) \
             VALUES ($1, $2, 'plan', 'proposed', '{}', $3)",
        )
        .bind(Uuid::now_v7())
        .bind(campaign)
        .bind(ago(age_days))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cutoffs = wrapt_privacy_api::Cutoffs {
        now: fx.clock.now(),
        before: [("campaigns.agent_action".to_owned(), ago(90))].into(),
        holds: LegalHolds::new([ids[1]]),
    };
    let report = handler
        .expire(&pcx(&fx, LegalHolds::new([ids[1]])), &cutoffs)
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 2, "{report:?}");
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.agent_action")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 2);
    // Non-system callers are refused.
    let user_cx = PrivacyCtx {
        ctx: fx.cx(member(1)),
        holds: LegalHolds::empty(),
        request: None,
    };
    assert!(handler.find(&user_cx, &subject()).await.is_err());
}

async fn waiting_on_a_lock(fx: &Fx) {
    for _ in 0..200 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity WHERE wait_event_type = 'Lock' AND datname = current_database()",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if n > 0 {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the erasure never reached the row's lock");
}

#[tokio::test]
async fn erasure_redacts_what_is_stored_now_and_advances_the_versions() {
    let fx = Fx::new().await;
    let (c, id) = fixture(&fx, "Concurrent erasure").await;
    let before: wrapt_core::Version =
        sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    let spend: (Uuid, i64) =
        sqlx::query_as("SELECT id, version FROM campaigns.spend_entry WHERE campaign_id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();

    // An editor holds the campaign row and replaces the audience while the erasure waits.
    let mut hold = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM campaigns.campaign WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_one(&mut *hold)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.person_redirect (loser_key, winner_key, merged_at) VALUES ('P-7', 'P-9', now())",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cx = pcx(&fx, LegalHolds::empty());
    let erase = tokio::spawn(async move {
        handler
            .erase(&cx, &subject(), EraseMode::Pseudonymize)
            .await
    });
    waiting_on_a_lock(&fx).await;
    sqlx::query(
        "UPDATE campaigns.campaign SET audience = 'Fresh audience, no one named' WHERE id = $1",
    )
    .bind(id)
    .execute(&mut *hold)
    .await
    .unwrap();
    hold.commit().await.unwrap();
    erase.await.unwrap().unwrap();

    let audience: String =
        sqlx::query_scalar("SELECT audience FROM campaigns.campaign WHERE id = $1")
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        audience, "Fresh audience, no one named",
        "the edit survives"
    );
    let after = texts(&fx, id).await;
    assert!(!after.contains(NAME) && !after.contains(EMAIL), "{after}");

    // The version moved, so an editor who read the campaign before cannot write it back.
    let stale = fx
        .service
        .update(
            &fx.cx(member(1)),
            &c.key,
            crate::support::patch(json!({"audience": "Restored text"})),
            Some(before),
        )
        .await;
    assert!(matches!(
        stale,
        Err(wrapt_campaigns_api::CampaignsError::VersionConflict { .. })
    ));
    let now: i64 = sqlx::query_scalar("SELECT version FROM campaigns.spend_entry WHERE id = $1")
        .bind(spend.0)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert!(now > spend.1, "the spend entry's version advanced too");
    assert_eq!(fx.event_count("campaigns.campaign.updated").await, 0);
}

#[tokio::test]
async fn the_inventory_declares_every_table_including_the_agent_request_tables() {
    let fx = Fx::new().await;
    let entry = wrapt_campaigns::privacy_entry(
        std::sync::Arc::new(CampaignsPrivacy::new(&fx.deps)),
        365,
        365,
    );
    let registry = wrapt_privacy_api::PrivacyRegistry::builder()
        .entry(entry)
        .build()
        .unwrap();
    let stores = registry.stores();
    for store in ["campaigns.agent_request", "campaigns.agent_first_write"] {
        assert_eq!(stores.get(store).map(Vec::len), Some(1), "{store}");
    }
    // No table of the schema is left out of the inventory.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'campaigns' \
         AND table_type = 'BASE TABLE' AND table_name NOT LIKE '\\_%' ORDER BY table_name",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for t in tables {
        assert!(
            stores.contains_key(format!("campaigns.{t}").as_str()),
            "campaigns.{t} is not declared"
        );
    }
}

#[tokio::test]
async fn the_replay_records_of_a_person_are_found_and_deleted_with_them() {
    let fx = Fx::new().await;
    let me = crate::support::user(5).as_uuid();
    let other = crate::support::user(6).as_uuid();
    for (actor, key) in [
        (format!("TH-1:{me}"), "a"),
        (format!("pat:{me}"), "b"),
        (format!("TH-1:{other}"), "c"),
    ] {
        sqlx::query(
            "INSERT INTO campaigns.agent_request (actor_key, idempotency_key, request_hash, result, created_at) \
             VALUES ($1, $2, 'h', '{}', now())",
        )
        .bind(actor)
        .bind(key)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let handler = CampaignsPrivacy::new(&fx.deps);
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![me];
    let found = handler
        .find(&pcx(&fx, LegalHolds::empty()), &s)
        .await
        .unwrap();
    let f = found
        .iter()
        .find(|f| f.store == "campaigns.agent_request")
        .unwrap();
    assert_eq!(f.count, 2);
    let report = handler
        .erase(&pcx(&fx, LegalHolds::empty()), &s, EraseMode::Delete)
        .await
        .unwrap();
    assert!(report.total_changed() >= 2, "{report:?}");
    let left: Vec<String> = sqlx::query_scalar("SELECT actor_key FROM campaigns.agent_request")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [format!("TH-1:{other}")]);
}

async fn queue(fx: &Fx, answer: &str, seen_days_ago: i64) {
    let seen = fx.clock.now().as_jiff() - jiff::SignedDuration::from_secs(86_400 * seen_days_ago);
    sqlx::query(
        "INSERT INTO campaigns.self_report_unmapped (answer, count, first_seen_at, last_seen_at) \
         VALUES ($1, 2, $2, $2)",
    )
    .bind(answer)
    .bind(wrapt_core::time::Timestamp::from_jiff(seen))
    .execute(fx.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn erasure_writes_the_tombstone_and_clears_queued_answers_that_name_the_subject() {
    let fx = Fx::new().await;
    queue(&fx, "podcast with jane rowan", 1).await;
    queue(&fx, "a friend told me", 1).await;
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cx = pcx(&fx, LegalHolds::empty());

    let found = handler.find(&cx, &subject()).await.unwrap();
    let hit = found
        .iter()
        .find(|f| f.store == "campaigns.self_report_unmapped")
        .unwrap();
    assert_eq!((hit.relation.as_str(), hit.count), ("text", 1), "{found:?}");
    let bundle = handler.export(&cx, &subject()).await.unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "campaigns.self_report_unmapped")
        .unwrap();
    assert_eq!(section.rows.len(), 1);
    assert_eq!(section.rows[0].data["answer"], "podcast with jane rowan");
    assert!(
        section.rows[0].acl.is_none(),
        "an administrator's record, tied to no campaign"
    );

    let report = handler
        .erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert!(report.total_changed() >= 1, "{report:?}");
    let left: Vec<String> = sqlx::query_scalar("SELECT answer FROM campaigns.self_report_unmapped")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(
        left,
        ["a friend told me"],
        "an answer that names nobody stays"
    );
    let tombstones: Vec<String> =
        sqlx::query_scalar("SELECT person_key FROM campaigns.erased_person")
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstones, ["P-7"]);
    // A replay writes the tombstone once and reports nothing more.
    let again = handler
        .erase(&cx, &subject(), EraseMode::Pseudonymize)
        .await
        .unwrap();
    assert_eq!((again.total_changed(), again.total_retained()), (0, 0));
}

#[tokio::test]
async fn the_unmapped_queue_expires_after_180_days_without_a_sighting() {
    let fx = Fx::new().await;
    queue(&fx, "old answer", 200).await;
    queue(&fx, "recent answer", 10).await;
    let handler = CampaignsPrivacy::new(&fx.deps);
    let before = wrapt_core::time::Timestamp::from_jiff(
        fx.clock.now().as_jiff() - jiff::SignedDuration::from_secs(86_400 * 180),
    );
    let cutoffs = wrapt_privacy_api::Cutoffs {
        now: fx.clock.now(),
        before: [("campaigns.self_report_unmapped".to_owned(), before)].into(),
        holds: LegalHolds::empty(),
    };
    let report = handler
        .expire(&pcx(&fx, LegalHolds::empty()), &cutoffs)
        .await
        .unwrap();
    assert_eq!(report.total_deleted(), 1, "{report:?}");
    let left: Vec<String> = sqlx::query_scalar("SELECT answer FROM campaigns.self_report_unmapped")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, ["recent answer"]);
}

#[tokio::test]
async fn erasure_waits_for_a_lead_writer_of_the_person_and_removes_what_it_wrote() {
    let fx = Fx::new().await;
    let (_, id) = fixture(&fx, "Erasure against a writer").await;
    // A lead writer holds the person's lock and has inserted a link, uncommitted.
    let mut writer = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('campaigns.person:P-7', 0))")
        .execute(&mut *writer)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO campaigns.lead_link (id, campaign_id, person_key, basis, models, evidence, created_at) \
         VALUES ($1, $2, 'P-7', 'manual', '{}', '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(&mut *writer)
    .await
    .unwrap();
    let handler = CampaignsPrivacy::new(&fx.deps);
    let cx = pcx(&fx, LegalHolds::empty());
    let erase = tokio::spawn(async move {
        handler
            .erase(&cx, &subject(), EraseMode::Pseudonymize)
            .await
    });
    waiting_on_a_lock(&fx).await;
    assert!(!erase.is_finished(), "the erasure waits for the writer");
    writer.commit().await.unwrap();
    erase.await.unwrap().unwrap();
    assert_eq!(
        lead_links(&fx, id, "P-7").await,
        0,
        "the late link is erased too"
    );
    let tombstones: i64 =
        sqlx::query_scalar("SELECT count(*) FROM campaigns.erased_person WHERE person_key = 'P-7'")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(tombstones, 1);
    let redirects: i64 = sqlx::query_scalar("SELECT count(*) FROM campaigns.person_redirect")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(redirects, 0, "the merge redirect of the subject is gone");
}

const HOLDOUT_AUDIENCE: &str = "Readers who know Jane Rowan, jane.rowan@orchard.example";

/// A campaign whose holdout text names the subject.
async fn holdout_fixture(fx: &Fx, name: &str) -> (wrapt_campaigns_api::Campaign, Uuid) {
    let cx = fx.cx(member(1));
    let c = fx.draft(&member(1), name).await;
    fx.service
        .set_experiment(
            &cx,
            &c.key,
            cmd(json!({"holdout": {"audience": HOLDOUT_AUDIENCE, "size_pct": 10, "duration_days": 30,
                "note": format!("Ask {NAME} first")}})),
            None,
        )
        .await
        .unwrap();
    let id: Uuid = sqlx::query_scalar("SELECT id FROM campaigns.campaign WHERE number = $1")
        .bind(c.key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (c, id)
}

async fn holdout_text(fx: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT holdout::text FROM campaigns.campaign WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_holdout_text_is_found_exported_erased_and_held_like_other_campaign_text() {
    let fx = Fx::new().await;
    let (c, id) = holdout_fixture(&fx, "Holdout free").await;
    let (_, held) = holdout_fixture(&fx, "Holdout held").await;
    let handler = CampaignsPrivacy::new(&fx.deps);

    // Find: both campaigns' holdouts name the subject (one text row each).
    let found = handler
        .find(&pcx(&fx, LegalHolds::empty()), &subject())
        .await
        .unwrap();
    let rows = found
        .iter()
        .find(|f| f.store == "campaigns.campaign" && f.relation == "text")
        .map_or(0, |f| f.count);
    assert_eq!(rows, 2, "{found:?}");

    // Export carries the campaign row with its campaign's ACL.
    let bundle = handler
        .export(&pcx(&fx, LegalHolds::empty()), &subject())
        .await
        .unwrap();
    let section = bundle
        .sections
        .iter()
        .find(|s| s.store == "campaigns.campaign")
        .unwrap();
    assert!(
        section
            .rows
            .iter()
            .any(|r| r.acl.as_ref().is_some_and(|a| a.entity_id == Some(id)))
    );
    assert!(
        section
            .rows
            .iter()
            .any(|r| r.data.to_string().contains("holdout")),
        "{section:?}"
    );

    // Erase under a hold on the second campaign: the first is redacted and its version advances,
    // the held one keeps its text and is reported retained.
    let before: i64 = sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let report = handler
        .erase(
            &pcx(&fx, LegalHolds::new([held])),
            &subject(),
            EraseMode::Pseudonymize,
        )
        .await
        .unwrap();
    let text = holdout_text(&fx, id).await;
    assert!(!text.contains(NAME) && !text.contains(EMAIL), "{text}");
    assert!(
        text.contains("[erased]") && text.contains("\"size_pct\": 10"),
        "{text}"
    );
    let kept = holdout_text(&fx, held).await;
    assert!(kept.contains(NAME) && kept.contains(EMAIL), "{kept}");
    let after: i64 = sqlx::query_scalar("SELECT version FROM campaigns.campaign WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(after, before + 1);
    assert!(report.total_retained() > 0, "{report:?}");

    // An editor who read the version before the erasure cannot write the erased text back.
    let stale = c.version.next().unwrap();
    assert!(matches!(
        fx.service
            .set_experiment(
                &fx.cx(member(1)),
                &c.key,
                cmd(json!({"holdout": {"audience": "Restored", "size_pct": 10, "duration_days": 30}})),
                Some(stale),
            )
            .await
            .unwrap_err(),
        wrapt_campaigns_api::CampaignsError::VersionConflict { .. }
    ));
}

#[tokio::test]
async fn the_ad_spend_import_tables_are_declared_not_personal() {
    let fx = Fx::new().await;
    let entry = wrapt_campaigns::privacy_entry(
        std::sync::Arc::new(CampaignsPrivacy::new(&fx.deps)),
        365,
        365,
    );
    for table in [
        "ad_account",
        "platform_object",
        "ad_mapping",
        "ad_spend_day",
        "ad_stage_day",
        "ad_reach_window",
        "import_run",
    ] {
        let key = format!("campaigns.{table}");
        assert!(
            entry.not_personal.contains(&key.as_str()),
            "{key} is declared not_personal"
        );
        assert!(
            entry
                .categories
                .iter()
                .all(|c| !c.stores.contains(&key.as_str())),
            "{key} is in no personal category"
        );
    }
}
