//! The C15 registry entry and the handler: erase, redaction of other people's rows, hold-aware
//! retention (24-month send requests, 90-day closed drafts).

use std::collections::BTreeMap;
use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::{
    Category, Cutoffs, EraseAction, EraseMode, LegalHolds, PrivacyCtx, PrivacyHandler,
    PrivacyRegistry, Retention, SubjectIdentifiers, SubjectKind,
};

use crate::support::{Fx, user};

fn handler(fx: &Fx) -> Arc<wrapt_outreach::OutreachPrivacy> {
    Arc::new(wrapt_outreach::OutreachPrivacy::new(fx.test.db().clone()))
}

fn pcx(fx: &Fx, holds: LegalHolds) -> PrivacyCtx {
    PrivacyCtx::system("outreach", fx.clock.clone(), holds, None)
}

fn subject(n: u128) -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![user(n).as_uuid()];
    s
}

async fn request(fx: &Fx, sender: u128, key: &str, created: &str) {
    sqlx::query(
        "INSERT INTO outreach.send_request \
         (id, sender_user_id, idempotency_key, request_fingerprint, to_addrs, subject, status, \
          created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, 'f', '{a@x.example}', 'Hello', 'sent', $4::timestamptz, $4::timestamptz, '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(Uuid::now_v7())
    .bind(user(sender).as_uuid())
    .bind(key)
    .bind(created)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

async fn draft(fx: &Fx, on_behalf: u128, number: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO outreach.draft \
         (id, number, on_behalf_of_user_id, status, to_addrs, subject, body_md, submit_key, \
          request_fingerprint, created_at, updated_at, project_id) \
         VALUES ($1, $2, $3, 'proposed', '{a@x.example}', 's', 'b', $4, 'f', now(), now(), '01930000-0000-7000-8000-00000000de01')",
    )
    .bind(id)
    .bind(number)
    .bind(user(on_behalf).as_uuid())
    .bind(format!("draft:{on_behalf}:{number}"))
    .execute(fx.test.admin())
    .await
    .unwrap();
    id
}

async fn count(fx: &Fx, table: &str) -> i64 {
    let sql = match table {
        "send_request" => "SELECT count(*) FROM outreach.send_request",
        _ => "SELECT count(*) FROM outreach.draft",
    };
    sqlx::query_scalar(sql)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn the_entry_lists_every_table_and_the_24_month_rule() {
    let fx = Fx::new().await;
    let registry = PrivacyRegistry::builder()
        .entry(wrapt_outreach::privacy_entry(handler(&fx)))
        .build()
        .unwrap();
    let stores = registry.stores();
    for table in [
        "outreach.send_request",
        "outreach.draft",
        "outreach.apply_ledger",
    ] {
        assert_eq!(
            stores.get(table).map(Vec::as_slice),
            Some(&["outreach"][..]),
            "{table}"
        );
    }
    let rule = registry.rule("outreach.send_request").unwrap();
    assert_eq!(rule.default, Retention::Months(24));
    assert_eq!(rule.category, Category::Contact);
}

#[tokio::test]
async fn erasing_a_person_deletes_their_sends_and_drafts_only() {
    let fx = Fx::new().await;
    request(&fx, 1, "user:1:a", "2026-10-01T00:00:00Z").await;
    request(&fx, 2, "user:2:a", "2026-10-01T00:00:00Z").await;
    draft(&fx, 1, 1).await;
    draft(&fx, 2, 2).await;
    let h = handler(&fx);
    let found = h
        .find(&pcx(&fx, LegalHolds::empty()), &subject(1))
        .await
        .unwrap();
    assert_eq!(found.iter().map(|f| f.count).sum::<u64>(), 2);
    let report = h
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(1),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(report.total_changed(), 2);
    assert!(
        report
            .entries
            .iter()
            .any(|e| e.action == EraseAction::Deleted)
    );
    assert_eq!(
        (count(&fx, "send_request").await, count(&fx, "draft").await),
        (1, 1)
    );
    // Idempotent: a re-run finds nothing.
    let again = h
        .erase(
            &pcx(&fx, LegalHolds::empty()),
            &subject(1),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn a_held_draft_survives_an_erase_and_is_reported_retained() {
    let fx = Fx::new().await;
    let held = draft(&fx, 1, 1).await;
    let report = handler(&fx)
        .erase(
            &pcx(&fx, LegalHolds::new([held])),
            &subject(1),
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(count(&fx, "draft").await, 1);
    assert_eq!(report.total_retained(), 1);
}

#[tokio::test]
async fn expiry_deletes_old_send_requests_by_the_rule_cutoff() {
    let fx = Fx::new().await;
    request(&fx, 1, "user:1:old", "2024-01-01T00:00:00Z").await;
    request(&fx, 1, "user:1:new", "2026-10-01T00:00:00Z").await;
    let cutoff: Timestamp = "2025-01-01T00:00:00Z".parse().unwrap();
    let cutoffs = Cutoffs {
        now: "2026-11-03T00:00:00Z".parse().unwrap(),
        before: BTreeMap::from([("outreach.send_request".to_owned(), cutoff)]),
        holds: LegalHolds::empty(),
    };
    let report = handler(&fx)
        .expire(&pcx(&fx, LegalHolds::empty()), &cutoffs)
        .await
        .unwrap();
    assert_eq!(report.entries.iter().map(|e| e.deleted).sum::<u64>(), 1);
    assert_eq!(count(&fx, "send_request").await, 1);
}

#[tokio::test]
async fn only_the_system_may_run_a_handler() {
    let fx = Fx::new().await;
    let member = wrapt_core::principal::Principal::new(
        user(1),
        wrapt_core::principal::Role::Member,
        wrapt_core::principal::PrincipalKind::Session,
    );
    let cx = wrapt_core::Ctx::builder(
        wrapt_core::Actor::User { user_id: user(1) },
        member,
        fx.clock.clone(),
    )
    .build()
    .unwrap();
    let p = PrivacyCtx {
        ctx: cx,
        holds: LegalHolds::empty(),
        request: None,
    };
    assert!(handler(&fx).find(&p, &subject(1)).await.is_err());
}

async fn request_id(fx: &Fx, sender: u128, key: &str, created: &str) -> Uuid {
    request(fx, sender, key, created).await;
    sqlx::query_scalar("SELECT id FROM outreach.send_request WHERE idempotency_key = $1")
        .bind(key)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn close(fx: &Fx, id: Uuid, status: &str, closed: &str) {
    sqlx::query(
        "UPDATE outreach.draft SET status = $2, body_md = NULL, closed_at = $3::timestamptz WHERE id = $1",
    )
    .bind(id)
    .bind(status)
    .bind(closed)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

fn cutoffs(holds: LegalHolds) -> Cutoffs {
    Cutoffs {
        now: "2026-11-03T00:00:00Z".parse().unwrap(),
        before: BTreeMap::from([
            (
                "outreach.send_request".to_owned(),
                "2025-01-01T00:00:00Z".parse().unwrap(),
            ),
            (
                "outreach.draft".to_owned(),
                "2026-08-01T00:00:00Z".parse().unwrap(),
            ),
        ]),
        holds,
    }
}

#[tokio::test]
async fn a_held_send_request_survives_expiry_and_an_erase_of_its_sender() {
    let fx = Fx::new().await;
    let held = request_id(&fx, 1, "user:1:held", "2024-01-01T00:00:00Z").await;
    request(&fx, 1, "user:1:free", "2024-01-01T00:00:00Z").await;
    let holds = LegalHolds::new([held]);
    let report = handler(&fx)
        .expire(&pcx(&fx, holds.clone()), &cutoffs(holds.clone()))
        .await
        .unwrap();
    assert_eq!(report.entries.iter().map(|e| e.deleted).sum::<u64>(), 1);
    assert_eq!(count(&fx, "send_request").await, 1);
    let erased = handler(&fx)
        .erase(&pcx(&fx, holds), &subject(1), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(count(&fx, "send_request").await, 1, "the hold wins");
    assert_eq!(erased.total_retained(), 1);
}

#[tokio::test]
async fn closed_drafts_are_purged_after_90_days_unless_held_and_open_drafts_stay() {
    let fx = Fx::new().await;
    let old = draft(&fx, 1, 1).await;
    let held = draft(&fx, 1, 2).await;
    let recent = draft(&fx, 1, 3).await;
    let open = draft(&fx, 1, 4).await;
    close(&fx, old, "sent", "2026-06-01T00:00:00Z").await;
    close(&fx, held, "rejected", "2026-06-01T00:00:00Z").await;
    close(&fx, recent, "expired", "2026-10-20T00:00:00Z").await;
    let holds = LegalHolds::new([held]);
    handler(&fx)
        .expire(&pcx(&fx, holds.clone()), &cutoffs(holds))
        .await
        .unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM outreach.draft ORDER BY number")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![held, recent, open]);
}

#[tokio::test]
async fn erasing_a_recipient_redacts_their_address_in_other_peoples_rows() {
    let fx = Fx::new().await;
    request(&fx, 2, "user:2:a", "2026-10-01T00:00:00Z").await;
    sqlx::query(
        "UPDATE outreach.send_request SET to_addrs = '{Jonas@Kestrel.example, mara@orchid.example}', \
         cc_addrs = '{jonas@kestrel.example}', subject = 'Hello Jonas Example', \
         subject_refs = '[\"P-7\"]', source_kind = 'crm_person', source_ref = 'P-7'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let d = draft(&fx, 3, 1).await;
    sqlx::query(
        "UPDATE outreach.draft SET to_addrs = '{jonas@kestrel.example}', body_md = 'Hi Jonas Example, see jonas@kestrel.example' WHERE id = $1",
    )
    .bind(d)
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["jonas@kestrel.example".to_owned()];
    s.names = vec!["Jonas Example".to_owned()];
    s.person_refs = vec!["P-7".to_owned()];
    let h = handler(&fx);
    let found = h.find(&pcx(&fx, LegalHolds::empty()), &s).await.unwrap();
    assert_eq!(found.iter().map(|f| f.count).sum::<u64>(), 2);
    let report = h
        .erase(&pcx(&fx, LegalHolds::empty()), &s, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(report.total_changed(), 2);
    let mut all = String::new();
    for sql in [
        "SELECT to_jsonb(r)::text FROM outreach.send_request r",
        "SELECT to_jsonb(r)::text FROM outreach.draft r",
    ] {
        let rows: Vec<String> = sqlx::query_scalar(sql)
            .fetch_all(fx.test.admin())
            .await
            .unwrap();
        all.push_str(&rows.join(" "));
    }
    let lower = all.to_lowercase();
    assert!(!lower.contains("jonas") && !lower.contains("p-7"), "{all}");
    assert!(lower.contains("mara@orchid.example"), "others stay: {all}");
    // Idempotent.
    let again = h
        .erase(&pcx(&fx, LegalHolds::empty()), &s, EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(again.total_changed(), 0);
}

#[tokio::test]
async fn a_send_request_is_held_through_the_graph_entity_of_its_source() {
    let fx = Fx::new().await;
    let source = Uuid::now_v7();
    for key in ["user:1:held", "user:1:free"] {
        request(&fx, 1, key, "2024-01-01T00:00:00Z").await;
    }
    sqlx::query(
        "UPDATE outreach.send_request SET visibility_entity_id = $1 WHERE idempotency_key = 'user:1:held'",
    )
    .bind(source)
    .execute(fx.test.admin())
    .await
    .unwrap();
    // A real hold names a graph entity (the source), never a send request id.
    let holds = LegalHolds::new([source]);
    handler(&fx)
        .expire(&pcx(&fx, holds.clone()), &cutoffs(holds.clone()))
        .await
        .unwrap();
    assert_eq!(count(&fx, "send_request").await, 1);
    let report = handler(&fx)
        .erase(&pcx(&fx, holds), &subject(1), EraseMode::Delete)
        .await
        .unwrap();
    assert_eq!(count(&fx, "send_request").await, 1);
    assert_eq!(report.total_retained(), 1);
}

#[tokio::test]
async fn an_export_by_address_includes_the_rows_that_name_an_external_recipient() {
    let fx = Fx::new().await;
    request(&fx, 2, "user:2:a", "2026-10-01T00:00:00Z").await;
    request(&fx, 2, "user:2:b", "2026-10-01T00:00:00Z").await;
    sqlx::query(
        "UPDATE outreach.send_request SET to_addrs = '{jonas@kestrel.example}' WHERE idempotency_key = 'user:2:a'",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["jonas@kestrel.example".to_owned()];
    let bundle = handler(&fx)
        .export(&pcx(&fx, LegalHolds::empty()), &s)
        .await
        .unwrap();
    let rows: usize = bundle.sections.iter().map(|x| x.rows.len()).sum();
    assert_eq!(rows, 1, "only the message that names them");
}
