//! The person trash (retention plan D3, CRM half): a person who sat in the trash past the horizon
//! is hard-deleted with what hangs off them, through the privacy sweeper so legal holds apply.
//! Erased people are never deleted (the erased row is the CRM's tombstone). Fictional data only.

use serde_json::json;
use uuid::Uuid;
use wrapt_crm::CrmPrivacyHandler;
use wrapt_crm_api::{CrmError, EraseMode, SubjectIdentifiers};
use wrapt_privacy_api::{Cutoffs, ExpireReport, LegalHolds, PrivacyCtx, PrivacyHandler};

use crate::support::{Fx, cmd, pii_admin, pii_member, user};

const RULE: &str = "crm.person_trash";

fn handler(fx: &Fx) -> CrmPrivacyHandler {
    CrmPrivacyHandler::new(wrapt_crm::privacy(fx.deps.clone()))
}

fn cutoffs(fx: &Fx, holds: LegalHolds, with_rule: bool) -> Cutoffs {
    let now = fx.system_cx().now();
    let mut before = std::collections::BTreeMap::new();
    if with_rule {
        let cut = now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30);
        before.insert(RULE.to_owned(), wrapt_core::Timestamp::from_jiff(cut));
    }
    Cutoffs { now, before, holds }
}

async fn run_with(
    handler: &CrmPrivacyHandler,
    fx: &Fx,
    holds: LegalHolds,
    with_rule: bool,
) -> ExpireReport {
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    handler
        .expire(&pcx, &cutoffs(fx, holds, with_rule))
        .await
        .unwrap()
}

async fn run(fx: &Fx, holds: LegalHolds) -> ExpireReport {
    run_with(&handler(fx), fx, holds, true).await
}

fn purged_in(report: &ExpireReport) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == RULE && e.store == "crm.person")
        .map(|e| e.deleted)
        .sum()
}

async fn person(fx: &Fx, name: &str, email: &str) -> (String, Uuid) {
    let made = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": name, "email": email})),
        )
        .await
        .unwrap();
    let id = sqlx::query_scalar("SELECT id FROM crm.person WHERE number = $1")
        .bind(
            made.person
                .key
                .trim_start_matches("P-")
                .parse::<i64>()
                .unwrap(),
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (made.person.key, id)
}

/// Trashes the person as the service's delete does: `deleted_at` and the graph entity, `days` ago.
async fn trash(fx: &Fx, id: Uuid, days: i64) {
    let now = fx.system_cx().now();
    sqlx::query("UPDATE crm.person SET deleted_at = $2::timestamptz - make_interval(days => $3::int) WHERE id = $1")
        .bind(id)
        .bind(now)
        .bind(i32::try_from(days).unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1 AND state = 'active'")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// A company with a timeline item that links `person`, a field source, a touch row and a match
/// override for the person's key.
async fn hang_off(fx: &Fx, id: Uuid, key: &str, email: &str) {
    let admin = fx.test.admin();
    sqlx::query("INSERT INTO crm.field_source (entity_id, field_key, source_kind, applied_at, applied_by) VALUES ($1, 'title', 'user', now(), '{}')")
        .bind(id)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.person_touch (person_id, self_reported) VALUES ($1, 'a podcast')")
        .bind(id)
        .execute(admin)
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, created_by) VALUES ($1, 'email', $2, $3, $4)")
        .bind(Uuid::now_v7())
        .bind(format!("alt-{email}"))
        .bind(key)
        .bind(user(1).as_uuid())
        .execute(admin)
        .await
        .unwrap();
}

async fn company_item(fx: &Fx, person: Uuid, tag: &str) -> Uuid {
    let company: Uuid = sqlx::query_scalar("SELECT id FROM crm.company ORDER BY number LIMIT 1")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO crm.timeline_item (id, company_id, person_id, occurred_at, kind, source_module, subject_ref, visibility_ref, visibility_entity_id, dedupe_key, payload, updated_at) VALUES ($1, $2, $3, now(), 'meeting.held', 'meetings', NULL, 'C-1', $2, $4, '{}', now())")
        .bind(id)
        .bind(company)
        .bind(person)
        .bind(format!("meeting.held:{tag}"))
        .execute(fx.test.admin())
        .await
        .unwrap();
    id
}

async fn company(fx: &Fx) {
    fx.service
        .create_company(
            &fx.cx(pii_member(1)),
            cmd(json!({"name": "Kestrel Robotics"})),
        )
        .await
        .unwrap();
}

/// Rows that name the person: the row, emails, touch, field sources, merge records, overrides.
async fn footprint(fx: &Fx, id: Uuid, key: &str) -> i64 {
    let mut total: i64 = 0;
    for sql in [
        "SELECT count(*) FROM crm.person WHERE id = $1",
        "SELECT count(*) FROM crm.person_email WHERE person_id = $1",
        "SELECT count(*) FROM crm.person_touch WHERE person_id = $1",
        "SELECT count(*) FROM crm.field_source WHERE entity_id = $1",
        "SELECT count(*) FROM crm.merge_record WHERE entity = 'person' AND (into_id = $1 OR from_id = $1)",
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(id)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        total += n;
    }
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM crm.match_override WHERE target_ref = $1")
            .bind(key)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    total + n
}

async fn graph_state(fx: &Fx, id: Uuid) -> String {
    sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn merge(fx: &Fx, from: &str, into: &str) {
    fx.service
        .merge_person(&fx.cx(pii_admin(1)), from, cmd(json!({"into": into})), None)
        .await
        .unwrap();
}

fn by_ref(key: &str) -> SubjectIdentifiers {
    SubjectIdentifiers {
        emails: Vec::new(),
        person_refs: vec![key.to_owned()],
    }
}

async fn erase(fx: &Fx, subject: &SubjectIdentifiers) {
    wrapt_crm::privacy(fx.deps.clone())
        .erase(&fx.system_cx(), subject, EraseMode::Delete)
        .await
        .unwrap();
}

async fn refused(fx: &Fx, email: &str) {
    let err = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": "Again Example", "email": email})),
        )
        .await
        .unwrap_err();
    let CrmError::Invalid(errors) = err else {
        panic!("expected Invalid, got {err:?}")
    };
    assert_eq!(errors[0].code, "erased");
}

#[tokio::test]
async fn a_person_trashed_past_the_horizon_goes_with_what_hangs_off_them() {
    let fx = Fx::new().await;
    company(&fx).await;
    let (key, id) = person(&fx, "Rae Example", "rae@partner.example").await;
    let (loser_key, loser) = person(&fx, "Rae E. Example", "rae2@partner.example").await;
    merge(&fx, &loser_key, &key).await;
    hang_off(&fx, id, &key, "rae").await;
    hang_off(&fx, loser, &loser_key, "rae-loser").await;
    let item = company_item(&fx, id, "rae").await;
    trash(&fx, id, 31).await;
    assert!(footprint(&fx, id, &key).await > 0);
    assert!(footprint(&fx, loser, &loser_key).await > 0);

    let report = run(&fx, LegalHolds::empty()).await;

    assert_eq!(purged_in(&report), 1);
    assert_eq!(footprint(&fx, id, &key).await, 0);
    assert_eq!(footprint(&fx, loser, &loser_key).await, 0);
    assert_eq!(graph_state(&fx, id).await, "purged");
    let linked: Option<Uuid> =
        sqlx::query_scalar("SELECT person_id FROM crm.timeline_item WHERE id = $1")
            .bind(item)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(linked, None, "the company's timeline item stays, unlinked");
}

#[tokio::test]
async fn a_person_trashed_for_less_and_a_live_person_stay() {
    let fx = Fx::new().await;
    let (new_key, new) = person(&fx, "Sam Example", "sam@partner.example").await;
    let (live_key, live) = person(&fx, "Kim Example", "kim@partner.example").await;
    hang_off(&fx, new, &new_key, "sam").await;
    hang_off(&fx, live, &live_key, "kim").await;
    trash(&fx, new, 10).await;
    let (a, b) = (
        footprint(&fx, new, &new_key).await,
        footprint(&fx, live, &live_key).await,
    );

    let report = run(&fx, LegalHolds::empty()).await;

    assert_eq!(purged_in(&report), 0);
    assert_eq!(footprint(&fx, new, &new_key).await, a);
    assert_eq!(footprint(&fx, live, &live_key).await, b);
}

#[tokio::test]
async fn held_people_stay_and_so_does_a_survivor_whose_loser_is_held() {
    let fx = Fx::new().await;
    let (held_key, held) = person(&fx, "Hal Example", "hal@partner.example").await;
    let (surv_key, surv) = person(&fx, "Sue Example", "sue@partner.example").await;
    let (loser_key, loser) = person(&fx, "Sue E. Example", "sue2@partner.example").await;
    hang_off(&fx, held, &held_key, "hal").await;
    merge(&fx, &loser_key, &surv_key).await;
    hang_off(&fx, surv, &surv_key, "sue").await;
    trash(&fx, held, 31).await;
    trash(&fx, surv, 31).await;
    let (a, b, c) = (
        footprint(&fx, held, &held_key).await,
        footprint(&fx, surv, &surv_key).await,
        footprint(&fx, loser, &loser_key).await,
    );

    let report = run(&fx, LegalHolds::new([held, loser])).await;

    assert_eq!(purged_in(&report), 0);
    assert_eq!(footprint(&fx, held, &held_key).await, a);
    assert_eq!(footprint(&fx, surv, &surv_key).await, b);
    assert_eq!(footprint(&fx, loser, &loser_key).await, c);
}

#[tokio::test]
async fn an_erased_person_in_the_trash_stays_and_their_address_stays_refused() {
    let fx = Fx::new().await;
    let (key, id) = person(&fx, "Eli Example", "eli@partner.example").await;
    erase(&fx, &by_ref(&key)).await;
    trash(&fx, id, 31).await;
    let hashes: i64 = fx
        .scalar("SELECT count(*) FROM crm.erased_identifier")
        .await;
    assert!(hashes > 0);

    let report = run(&fx, LegalHolds::empty()).await;

    assert_eq!(purged_in(&report), 0);
    let status: String = sqlx::query_scalar("SELECT status FROM crm.person WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "erased");
    assert_eq!(
        fx.scalar::<i64>("SELECT count(*) FROM crm.erased_identifier")
            .await,
        hashes
    );
    refused(&fx, "eli@partner.example").await;
}

#[tokio::test]
async fn erasure_after_a_purge_still_records_the_address() {
    let fx = Fx::new().await;
    let (_, id) = person(&fx, "Ola Example", "ola@partner.example").await;
    trash(&fx, id, 31).await;
    let report = run(&fx, LegalHolds::empty()).await;
    assert_eq!(purged_in(&report), 1);
    assert_eq!(fx.count("person").await, 0);

    erase(
        &fx,
        &SubjectIdentifiers {
            emails: vec!["ola@partner.example".to_owned()],
            person_refs: Vec::new(),
        },
    )
    .await;

    refused(&fx, "ola@partner.example").await;
}

#[tokio::test]
async fn an_erased_loser_stays_as_a_tombstone_when_its_survivor_is_purged() {
    let fx = Fx::new().await;
    let (surv_key, surv) = person(&fx, "Una Example", "una@partner.example").await;
    let (loser_key, loser) = person(&fx, "Una E. Example", "una2@partner.example").await;
    merge(&fx, &loser_key, &surv_key).await;
    // Erasing a merged person erases the whole identity, so the state is set directly: the
    // loser is an erased tombstone still pointing at its trashed survivor.
    sqlx::query("UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, linkedin_url = NULL, title = NULL WHERE id = $1")
        .bind(loser)
        .execute(fx.test.admin())
        .await
        .unwrap();
    trash(&fx, surv, 31).await;

    let report = run(&fx, LegalHolds::empty()).await;

    assert_eq!(purged_in(&report), 1);
    assert_eq!(fx.count("person").await, 1);
    let (status, into): (String, Option<Uuid>) =
        sqlx::query_as("SELECT status, merged_into_id FROM crm.person WHERE id = $1")
            .bind(loser)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "erased");
    assert_eq!(into, None);
}

#[tokio::test]
async fn without_the_rule_in_the_cutoffs_nothing_is_purged() {
    let fx = Fx::new().await;
    let (key, id) = person(&fx, "Vic Example", "vic@partner.example").await;
    trash(&fx, id, 400).await;
    let before = footprint(&fx, id, &key).await;

    let report = run_with(&handler(&fx), &fx, LegalHolds::empty(), false).await;

    assert_eq!(purged_in(&report), 0);
    assert_eq!(footprint(&fx, id, &key).await, before);
}

/// A probe that says every module is off.
struct AllOff;

impl wrapt_plugins_api::ModuleProbe for AllOff {
    fn enabled(&self, _: &str) -> bool {
        false
    }
}

#[tokio::test]
async fn the_purge_runs_while_the_plugin_is_off() {
    let fx = Fx::new().await;
    let (_, id) = person(&fx, "Wes Example", "wes@partner.example").await;
    trash(&fx, id, 31).await;
    let off = CrmPrivacyHandler::new(wrapt_crm::privacy(wrapt_crm::CrmDeps {
        availability: std::sync::Arc::new(AllOff),
        ..fx.deps.clone()
    }));

    let report = run_with(&off, &fx, LegalHolds::empty(), true).await;

    assert_eq!(purged_in(&report), 1);
    assert_eq!(fx.count("person").await, 0);
}

#[tokio::test]
async fn the_entry_carries_the_person_trash_rule_as_a_sweeper_rule() {
    use wrapt_privacy_api::{Enforcement, Retention};
    let fx = Fx::new().await;
    let rule = |days: Option<u32>| {
        let mut h = handler(&fx);
        if let Some(days) = days {
            h = h.with_person_trash_days(days);
        }
        let entry = wrapt_crm::privacy_entry(std::sync::Arc::new(h));
        let rule = entry
            .retention
            .iter()
            .find(|r| r.key == wrapt_crm::PERSON_TRASH_RULE)
            .expect("the rule")
            .clone();
        assert_eq!(rule.enforcement, Enforcement::Sweeper);
        rule.default
    };
    assert_eq!(rule(Some(30)), Retention::Days(30));
    assert_eq!(rule(Some(0)), Retention::Indefinite);
    assert_eq!(rule(None), Retention::Indefinite);
}

#[tokio::test]
async fn the_sweep_pauses_quietly_while_the_crm_is_switched_off() {
    let fx = Fx::new().await;
    let (key, id) = person(&fx, "Xan Example", "xan@partner.example").await;
    trash(&fx, id, 31).await;
    let before = footprint(&fx, id, &key).await;
    fx.gate(false).await;

    let report = run(&fx, LegalHolds::empty()).await;

    assert_eq!(purged_in(&report), 0);
    assert!(report.entries.iter().all(|e| e.rule != RULE));
    assert_eq!(footprint(&fx, id, &key).await, before);
}

#[tokio::test]
async fn retained_mentions_are_scrubbed_with_the_purge_and_the_person_can_come_back() {
    const NAME: &str = "Ada Example";
    const EMAIL: &str = "ada@acme.example";
    let fx = Fx::new().await;
    company(&fx).await;
    let (key, id) = person(&fx, NAME, EMAIL).await;
    let (other_key, other) = person(&fx, "Bo Example", "bo@acme.example").await;
    let item = company_item(&fx, id, "ada-linked").await;
    sqlx::query("UPDATE crm.timeline_item SET payload = $2 WHERE id = $1")
        .bind(item)
        .bind(json!({"note": format!("Wrote to {EMAIL}")}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let unlinked = company_item(&fx, other, "ada-unlinked").await;
    sqlx::query("UPDATE crm.timeline_item SET person_id = NULL, payload = $2 WHERE id = $1")
        .bind(unlinked)
        .bind(json!({"note": format!("Met {NAME} at the fair")}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("INSERT INTO crm.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) VALUES ('user:x', 'k-ada', 'crm.add_contact', 'h', $1, now())")
        .bind(json!({"status": "applied", "ref": key, "person": {"full_name": NAME, "emails": [EMAIL]}}))
        .execute(fx.test.admin())
        .await
        .unwrap();
    let bo_note: serde_json::Value =
        sqlx::query_scalar("SELECT payload FROM crm.timeline_item WHERE id = $1")
            .bind(company_item(&fx, other, "bo").await)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    trash(&fx, id, 31).await;
    let other_before = footprint(&fx, other, &other_key).await;

    let report = run(&fx, LegalHolds::empty()).await;
    assert_eq!(purged_in(&report), 1);

    let texts: Vec<String> = sqlx::query_scalar(
        "SELECT payload::text FROM crm.timeline_item UNION ALL SELECT result::text FROM crm.tool_request",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for text in &texts {
        assert!(
            !text.contains(NAME) && !text.contains(EMAIL),
            "left: {text}"
        );
    }
    let p = wrapt_crm::privacy(fx.deps.clone());
    for subject in [
        SubjectIdentifiers {
            emails: vec![EMAIL.to_owned()],
            person_refs: Vec::new(),
        },
        by_ref(&key),
    ] {
        let found = p.find(&fx.system_cx(), &subject).await.unwrap();
        assert!(found.is_empty(), "found {found:?}");
    }
    // A person who was never trashed is untouched.
    assert_eq!(footprint(&fx, other, &other_key).await, other_before);
    let still: serde_json::Value = sqlx::query_scalar(
        "SELECT payload FROM crm.timeline_item WHERE dedupe_key = 'meeting.held:bo'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(still, bo_note);
    // Purged, not erased: the address is not refused.
    let again = fx
        .service
        .ensure_person(
            &fx.cx(pii_member(1)),
            cmd(json!({"full_name": NAME, "email": EMAIL})),
        )
        .await
        .unwrap();
    assert!(again.created);
}

// A company under a legal hold keeps its trashed people and their affiliation (crm-person-hold).

/// The merge and erasure lock key (`MERGE_ERASURE_LOCK` in `service/merge.rs`).
const MERGE_ERASURE_LOCK: i64 = 0x4352_4d5f_4d45_5247;

/// A company; returns its key and id.
async fn company_named(fx: &Fx, name: &str, domain: &str) -> (String, Uuid) {
    let made = fx
        .service
        .create_company(
            &fx.cx(pii_member(1)),
            cmd(json!({"name": name, "domains": [domain]})),
        )
        .await
        .unwrap();
    let id = sqlx::query_scalar("SELECT id FROM crm.company WHERE number = $1")
        .bind(made.key.trim_start_matches("C-").parse::<i64>().unwrap())
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    (made.key, id)
}

/// Affiliates the person with the company through the service, so the Directory mirror is
/// written; an ended one is created and then ended.
async fn affiliate(fx: &Fx, person_key: &str, company_key: &str, current: bool) {
    let cx = fx.cx(pii_admin(1));
    fx.service
        .add_contact(&cx, company_key, cmd(json!({"person": person_key})))
        .await
        .unwrap();
    if !current {
        fx.service
            .update_contact(
                &cx,
                company_key,
                person_key,
                cmd(json!({"is_current": false})),
            )
            .await
            .unwrap();
    }
}

async fn affiliated(fx: &Fx, person: Uuid, company: Uuid) -> bool {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.affiliation WHERE person_id = $1 AND company_id = $2",
    )
    .bind(person)
    .bind(company)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    n > 0
}

/// Trashes the person in both stores with the same `deleted_at`, and the Directory copy in the
/// state the mirror writes for a trashed person.
async fn trash_both(fx: &Fx, id: Uuid, days: i64) {
    trash(fx, id, days).await;
    sqlx::query(
        "UPDATE directory.person SET deleted_at = (SELECT deleted_at FROM crm.person WHERE id = $1), \
         status = 'trashed' WHERE id = $1",
    )
    .bind(id)
    .execute(fx.test.admin())
    .await
    .unwrap();
}

/// A company trashed `days` ago.
async fn trash_company(fx: &Fx, id: Uuid, days: i64) {
    let now = fx.system_cx().now();
    sqlx::query("UPDATE crm.company SET deleted_at = $2::timestamptz - make_interval(days => $3::int) WHERE id = $1")
        .bind(id)
        .bind(now)
        .bind(i32::try_from(days).unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1 AND state = 'active'")
        .bind(id)
        .execute(fx.test.admin())
        .await
        .unwrap();
}

async fn company_exists(fx: &Fx, id: Uuid) -> bool {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.company WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    n > 0
}

/// Runs the person trash and the deal and company trash together.
async fn run_both(fx: &Fx, holds: LegalHolds) -> ExpireReport {
    let now = fx.system_cx().now();
    let cut =
        wrapt_core::Timestamp::from_jiff(now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30));
    let before = [RULE, "crm.trash"]
        .iter()
        .map(|r| ((*r).to_owned(), cut))
        .collect();
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    handler(fx)
        .expire(&pcx, &Cutoffs { now, before, holds })
        .await
        .unwrap()
}

fn company_purged_in(report: &ExpireReport) -> u64 {
    report
        .entries
        .iter()
        .filter(|e| e.rule == "crm.trash" && e.store == "crm.company")
        .map(|e| e.deleted)
        .sum()
}

async fn directory_has(fx: &Fx, id: Uuid) -> bool {
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.person WHERE id = $1")
        .bind(id)
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    n > 0
}

async fn open_works_at(fx: &Fx, person: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM directory.relation WHERE kind = 'works_at' AND from_id = $1 AND valid_to IS NULL",
    )
    .bind(person)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

/// The person's `directory.relation` rows, open and closed, as one text.
async fn relation_history(fx: &Fx, person: Uuid) -> String {
    sqlx::query_scalar(
        "SELECT coalesce(string_agg(r::text, ',' ORDER BY r.id), '') FROM directory.relation r WHERE r.from_id = $1",
    )
    .bind(person)
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_trashed_person_affiliated_with_a_held_company_stays_with_the_affiliation() {
    let fx = Fx::new().await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, true).await;
    hang_off(&fx, id, &key, "rae").await;
    trash_both(&fx, id, 31).await;
    let before = footprint(&fx, id, &key).await;
    super::directory_dual_write::assert_mirrors(&fx, "before the sweep").await;

    let report = run(&fx, LegalHolds::new([c])).await;

    assert_eq!(purged_in(&report), 0);
    assert_eq!(footprint(&fx, id, &key).await, before);
    assert!(affiliated(&fx, id, c).await);
    assert_eq!(graph_state(&fx, id).await, "deleted");
    assert!(directory_has(&fx, id).await);
    assert_eq!(open_works_at(&fx, id).await, 1);
    super::directory_dual_write::assert_mirrors(&fx, "after the held sweep").await;
}

#[tokio::test]
async fn an_ended_affiliation_to_a_held_company_keeps_the_person_too() {
    let fx = Fx::new().await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, false).await;
    trash_both(&fx, id, 31).await;
    let history = relation_history(&fx, id).await;
    super::directory_dual_write::assert_mirrors(&fx, "before the sweep").await;

    let report = run(&fx, LegalHolds::new([c])).await;

    assert_eq!(purged_in(&report), 0);
    let current: bool = sqlx::query_scalar(
        "SELECT is_current FROM crm.affiliation WHERE person_id = $1 AND company_id = $2",
    )
    .bind(id)
    .bind(c)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(!current, "the ended affiliation is still there");
    assert_eq!(open_works_at(&fx, id).await, 0);
    assert_eq!(relation_history(&fx, id).await, history);
    super::directory_dual_write::assert_mirrors(&fx, "after the held sweep").await;
}

#[tokio::test]
async fn the_person_goes_on_the_next_sweep_once_the_company_hold_is_released() {
    let fx = Fx::new().await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, true).await;
    hang_off(&fx, id, &key, "rae").await;
    trash_both(&fx, id, 31).await;

    assert_eq!(purged_in(&run(&fx, LegalHolds::new([c])).await), 0);
    assert!(affiliated(&fx, id, c).await);

    assert_eq!(purged_in(&run(&fx, LegalHolds::empty()).await), 1);
    assert_eq!(footprint(&fx, id, &key).await, 0);
    assert!(!affiliated(&fx, id, c).await);
    assert_eq!(graph_state(&fx, id).await, "purged");
    assert!(!directory_has(&fx, id).await);
    super::directory_dual_write::assert_mirrors(&fx, "after the release").await;

    assert_eq!(purged_in(&run(&fx, LegalHolds::empty()).await), 0);
}

#[tokio::test]
async fn a_person_affiliated_only_with_unheld_companies_goes_as_today() {
    let fx = Fx::new().await;
    let (k1, c1) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (k2, c2) = company_named(&fx, "Northwind Traders", "northwind.example").await;
    let (_, c3) = company_named(&fx, "Larkspur Labs", "larkspur.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &k1, true).await;
    affiliate(&fx, &key, &k2, true).await;
    trash_both(&fx, id, 31).await;

    let report = run(&fx, LegalHolds::new([c3])).await;

    assert_eq!(purged_in(&report), 1);
    assert!(!affiliated(&fx, id, c1).await && !affiliated(&fx, id, c2).await);
    assert_eq!(footprint(&fx, id, &key).await, 0);
}

#[tokio::test]
async fn a_hold_on_a_company_merged_into_the_persons_company_keeps_the_person() {
    let fx = Fx::new().await;
    let (lkey, lc) = company_named(&fx, "Larkspur Labs", "larkspur.example").await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, true).await;
    fx.service
        .merge_company(
            &fx.cx(pii_admin(1)),
            &lkey,
            cmd(json!({"into": ckey})),
            None,
        )
        .await
        .unwrap();
    trash_both(&fx, id, 31).await;

    let report = run(&fx, LegalHolds::new([lc])).await;
    assert_eq!(purged_in(&report), 0);
    assert!(affiliated(&fx, id, c).await);

    assert_eq!(purged_in(&run(&fx, LegalHolds::empty()).await), 1);
    assert!(!affiliated(&fx, id, c).await);
}

#[tokio::test]
async fn an_affiliation_of_a_person_merged_into_them_to_a_held_company_keeps_the_survivor() {
    let fx = Fx::new().await;
    let (_, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@partner.example").await;
    let (loser_key, loser) = person(&fx, "Rae E. Example", "rae2@partner.example").await;
    merge(&fx, &loser_key, &key).await;
    // A row on the merged-away person, as the purge would delete with them.
    sqlx::query(
        "INSERT INTO crm.affiliation (person_id, company_id, source) VALUES ($1, $2, 'test')",
    )
    .bind(loser)
    .bind(c)
    .execute(fx.test.admin())
    .await
    .unwrap();
    trash(&fx, id, 31).await;

    let report = run(&fx, LegalHolds::new([c])).await;
    assert_eq!(purged_in(&report), 0);
    assert!(affiliated(&fx, loser, c).await);
    assert!(footprint(&fx, id, &key).await > 0);

    assert_eq!(purged_in(&run(&fx, LegalHolds::empty()).await), 1);
    assert!(!affiliated(&fx, loser, c).await);
}

#[tokio::test]
async fn a_held_trashed_company_keeps_its_trashed_person_and_both_go_after_release() {
    let fx = Fx::new().await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, true).await;
    trash(&fx, id, 31).await;
    trash_company(&fx, c, 31).await;

    let report = run_both(&fx, LegalHolds::new([c])).await;
    assert_eq!(purged_in(&report), 0);
    assert_eq!(company_purged_in(&report), 0);
    assert!(company_exists(&fx, c).await);
    assert!(affiliated(&fx, id, c).await);

    let report = run_both(&fx, LegalHolds::empty()).await;
    assert_eq!(purged_in(&report), 1);
    assert_eq!(company_purged_in(&report), 1);
    assert!(!company_exists(&fx, c).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_affiliation_to_a_held_company_written_while_the_purge_waits_keeps_the_person() {
    let fx = Fx::new().await;
    let (_, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    trash(&fx, id, 31).await;

    // An ordinary writer: no merge lock, only the foreign-key locks on the person and company.
    let mut writer = fx.test.admin().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO crm.affiliation (person_id, company_id, source) VALUES ($1, $2, 'test')",
    )
    .bind(id)
    .bind(c)
    .execute(&mut *writer)
    .await
    .unwrap();

    let (sweep, queued) = sweep_until_it_waits(&fx, LegalHolds::new([c])).await;
    writer.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the in-flight writer");
    assert_eq!(purged_in(&report), 0);
    assert!(affiliated(&fx, id, c).await);
    assert!(footprint(&fx, id, &key).await > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_company_merge_that_makes_the_persons_company_held_while_the_purge_waits_keeps_the_person()
 {
    let fx = Fx::new().await;
    let (_, lc) = company_named(&fx, "Larkspur Labs", "larkspur.example").await;
    let (ckey, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@kestrel.example").await;
    affiliate(&fx, &key, &ckey, true).await;
    trash(&fx, id, 31).await;

    // A transaction that holds the shared side, as a merge does.
    let mut merging = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(MERGE_ERASURE_LOCK)
        .execute(&mut *merging)
        .await
        .unwrap();

    let sweep = {
        let handler = std::sync::Arc::new(handler(&fx));
        let holds = LegalHolds::new([lc]);
        let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
        let cutoffs = cutoffs(&fx, holds, true);
        tokio::spawn(async move { handler.expire(&pcx, &cutoffs).await })
    };
    // Wait until the purge queues behind the merge (an ungranted advisory lock).
    let mut queued = false;
    for _ in 0..50 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            queued = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    sqlx::query("UPDATE crm.company SET status = 'merged', merged_into_id = $2 WHERE id = $1")
        .bind(lc)
        .bind(c)
        .execute(&mut *merging)
        .await
        .unwrap();
    merging.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the shared holder");
    assert_eq!(purged_in(&report), 0);
    assert!(affiliated(&fx, id, c).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_affiliation_of_a_merged_away_person_written_while_the_purge_waits_keeps_the_survivor() {
    let fx = Fx::new().await;
    let (_, c) = company_named(&fx, "Kestrel Robotics", "kestrel.example").await;
    let (key, id) = person(&fx, "Rae Example", "rae@partner.example").await;
    let (loser_key, loser) = person(&fx, "Rae E. Example", "rae2@partner.example").await;
    merge(&fx, &loser_key, &key).await;
    trash(&fx, id, 31).await;

    // An ordinary writer on the merged-away person: `FOR KEY SHARE` on its row, not the survivor's.
    let mut writer = fx.test.admin().begin().await.unwrap();
    sqlx::query(
        "INSERT INTO crm.affiliation (person_id, company_id, source) VALUES ($1, $2, 'test')",
    )
    .bind(loser)
    .bind(c)
    .execute(&mut *writer)
    .await
    .unwrap();

    let (sweep, queued) = sweep_until_it_waits(&fx, LegalHolds::new([c])).await;
    writer.commit().await.unwrap();
    let report = sweep.await.unwrap().unwrap();

    assert!(queued, "the purge waits for the in-flight writer");
    assert_eq!(purged_in(&report), 0);
    assert!(affiliated(&fx, loser, c).await);
    assert!(footprint(&fx, id, &key).await > 0);
}

/// Starts the sweep and waits (bounded) until a backend waits on a lock.
async fn sweep_until_it_waits(
    fx: &Fx,
    holds: LegalHolds,
) -> (
    tokio::task::JoinHandle<Result<ExpireReport, wrapt_privacy_api::PrivacyError>>,
    bool,
) {
    let handler = std::sync::Arc::new(handler(fx));
    let pcx = PrivacyCtx::system("crm", fx.clock.clone(), holds.clone(), None);
    let cutoffs = cutoffs(fx, holds, true);
    let sweep = tokio::spawn(async move { handler.expire(&pcx, &cutoffs).await });
    let mut queued = false;
    for _ in 0..50 {
        let waiting: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            queued = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    (sweep, queued)
}
