//! The Directory's merge events (CC3 G4b; CC6 D7, D9; ADR-0126 section 8, DR5b):
//! `directory.organization.merged` and `directory.person.merged` re-point the typed company links
//! and participants' person keys, and log every moved row in `meetings.merge_move`. The inputs of
//! the CRM-era tests changed in three ways only: the event type, the flat payload
//! (`from_id`, `from_ref`, `into_id`, `into_ref`, `merge_record_id`, `source_plugin`) and the
//! helper that emits it; every expectation about the rows is the same. Synthetic data at
//! `.example`.

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_crm_api::Relationship;
use wrapt_meetings_api::MeetingsError;
use wrapt_privacy_api::PrivacyHandler;

use super::support::Fx;
use super::support::crm::{matches, matches_with_persons};
use super::support::google::Cal;

const FROM: Uuid = Uuid::from_u128(0x0c12);
const INTO: Uuid = Uuid::from_u128(0x0c07);
const START: &str = "2026-10-21T10:00:00Z";
const END: &str = "2026-10-21T10:30:00Z";

const COMPANY_RECORD: Uuid = Uuid::from_u128(0xaa);
const PERSON_RECORD: Uuid = Uuid::from_u128(0xab);

fn merged(from: (Uuid, &str), into: (Uuid, &str), record: Uuid) -> Value {
    json!({
        "from_id": from.0, "from_ref": from.1,
        "into_id": into.0, "into_ref": into.1,
        "merge_record_id": record, "source_plugin": "crm"
    })
}

fn company_merged() -> Value {
    merged((FROM, "C-12"), (INTO, "C-7"), COMPANY_RECORD)
}

fn person_merged() -> Value {
    merged(
        (Uuid::from_u128(0x31), "P-31"),
        (Uuid::from_u128(0x09), "P-9"),
        PERSON_RECORD,
    )
}

async fn merge_company(f: &Fx) {
    f.emit_directory_merged("directory.organization.merged", "C-7", company_merged())
        .await;
    f.settle().await;
}

async fn rows(f: &Fx, id: Uuid) -> Vec<(String, String, Option<String>, bool, i32, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT company_ref, company_name, relationship, is_primary, participants, company_id \
         FROM meetings.meeting_company WHERE meeting_id = $1 ORDER BY company_ref",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn counters(f: &Fx, id: Uuid) -> (i64, i64) {
    sqlx::query_as("SELECT crm_fact_version, crm_input_gen FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// A meeting linked to `C-12` (id `FROM`), the way a match left it.
async fn on_c12(f: &Fx) -> Uuid {
    f.crm.answer(Ok(matches(&[(
        "C-12",
        "Kestrel Robotics Ltd",
        Some(Relationship::Customer),
        1,
    )])));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    sqlx::query("UPDATE meetings.meeting_company SET company_id = $2 WHERE meeting_id = $1")
        .bind(id)
        .bind(FROM)
        .execute(f.test.admin())
        .await
        .unwrap();
    id
}

#[tokio::test]
async fn company_merged_repoints_meeting_company_and_holds_follow_survivor() {
    let f = Fx::new().await;
    let id = on_c12(&f).await;
    // The Directory's event carries no names: the survivor is in the graph with its title, as
    // every organization is, and Meetings reads it from there (the CRM-era payload carried it).
    f.crm_entity(INTO, "C", 7, "Kestrel Robotics", None).await;
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        1,
    )])));
    merge_company(&f).await;
    assert_eq!(
        rows(&f, id).await,
        vec![(
            "C-7".into(),
            "Kestrel Robotics".into(),
            Some("customer".into()),
            true,
            1,
            Some(INTO)
        )]
    );
    // A hold on the survivor now holds the meeting.
    let number: i64 = sqlx::query_scalar("SELECT number FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let key = format!("M-{number}");
    f.privacy.held_ids.lock().unwrap().push(INTO);
    let ada = f.session(1, Role::Member);
    assert_eq!(
        f.svc.delete(&ada, &key, None).await,
        Err(MeetingsError::LegalHold)
    );
}

#[tokio::test]
async fn company_merged_into_company_already_on_meeting_merges_rows() {
    let f = Fx::new().await;
    // Survivor C-7 (no relationship, 2 people) and loser C-12 (customer, primary, 1 person).
    let mut answer = matches(&[
        (
            "C-12",
            "Kestrel Robotics Ltd",
            Some(Relationship::Customer),
            1,
        ),
        ("C-7", "Kestrel Robotics", None, 2),
    ]);
    answer.primary_company = Some(super::support::crm::company("C-12", "Kestrel Robotics Ltd"));
    f.crm.answer(Ok(answer));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    assert_eq!(rows(&f, id).await.len(), 2);
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        3,
    )])));
    merge_company(&f).await;
    let rows = rows(&f, id).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    let r = &rows[0];
    assert_eq!((r.0.as_str(), r.1.as_str()), ("C-7", "Kestrel Robotics"));
    assert_eq!(
        r.2.as_deref(),
        Some("customer"),
        "the survivor's null relationship is filled"
    );
    assert!(r.3, "primary when either was");
    assert_eq!(r.4, 3, "participants are summed");
}

#[tokio::test]
async fn person_merged_repoints_participant_person_ref_and_rematches() {
    let f = Fx::new().await;
    f.crm.person("pat@northwind.example", "P-31", "Pat Kestrel");
    f.crm.answer(Ok(matches_with_persons(
        &[("P-31", "Pat Kestrel")],
        &[("C-1", "Northwind", Some(Relationship::Customer), 1)],
    )));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    let before = f.crm.requests().len();
    // The CRM now names the survivor, with its own spelling of the name.
    f.crm.answer(Ok(matches_with_persons(
        &[("P-9", "Pat K. Example")],
        &[("C-1", "Northwind", Some(Relationship::Customer), 1)],
    )));
    f.crm
        .person("pat@northwind.example", "P-9", "Pat K. Example");
    f.emit_directory_merged("directory.person.merged", "P-9", person_merged())
        .await;
    f.settle().await;
    let people: Vec<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT person_ref, person_name FROM meetings.participant \
         WHERE meeting_id = $1 AND NOT internal",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        people,
        vec![(Some("P-9".into()), Some("Pat K. Example".into()))]
    );
    assert!(
        f.crm.requests().len() > before,
        "the meeting was matched again"
    );
}

#[tokio::test]
async fn merged_event_replay_is_idempotent() {
    let f = Fx::new().await;
    let id = on_c12(&f).await;
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        1,
    )])));
    merge_company(&f).await;
    assert_eq!(rows(&f, id).await[0].0, "C-7");
    let state = (
        rows(&f, id).await,
        counters(&f, id).await,
        f.outbox("meetings.meeting.updated").await.len(),
        f.crm.requests().len(),
    );
    // The same payload again (a redelivery, or a second event after the first was applied).
    merge_company(&f).await;
    f.emit_directory_merged("directory.person.merged", "P-9", person_merged())
        .await;
    f.settle().await;
    assert_eq!(
        state,
        (
            rows(&f, id).await,
            counters(&f, id).await,
            f.outbox("meetings.meeting.updated").await.len(),
            f.crm.requests().len(),
        )
    );
}

#[tokio::test]
async fn company_merged_emits_meeting_updated_crm_and_bumps_fact_version() {
    let f = Fx::new().await;
    let id = on_c12(&f).await;
    // A meeting on another company is left alone.
    f.crm.answer(Ok(matches(&[("C-1", "Northwind", None, 1)])));
    f.cal(&Cal::new("evt2", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z").meet("oth-defg-hij"))
        .await;
    let other = f
        .live_meetings()
        .await
        .into_iter()
        .find(|m| *m != id)
        .unwrap();
    let (fact, generation) = counters(&f, id).await;
    let (other_fact, other_gen) = counters(&f, other).await;
    let updates = f.outbox("meetings.meeting.updated").await.len();
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        1,
    )])));
    merge_company(&f).await;
    let (fact2, gen2) = counters(&f, id).await;
    assert!(fact2 > fact, "the feed fact has a new version");
    assert!(gen2 > generation, "the input generation advanced");
    assert_eq!(counters(&f, other).await, (other_fact, other_gen));
    let all = f.outbox("meetings.meeting.updated").await;
    let new: Vec<&Value> = all[updates..]
        .iter()
        .filter(|p| p["meeting_id"] == json!(id))
        .collect();
    assert!(
        new.iter().any(|p| p["fields"]
            .as_array()
            .is_some_and(|a| a.contains(&json!("crm")))),
        "{new:?}"
    );
}

const GROUP: Uuid = Uuid::from_u128(0x0c03);

/// A parked A->B event replays after B->C: the meeting ends on C, not on the loser B.
#[tokio::test]
async fn a_parked_company_merge_replayed_after_a_later_merge_lands_on_the_final_survivor() {
    let f = Fx::new().await;
    let id = on_c12(&f).await;
    // C-3 is the final survivor; C-12 -> C-7 -> C-3 in the graph.
    f.crm_entity(GROUP, "C", 3, "Kestrel Robotics Group", None)
        .await;
    f.crm_entity(INTO, "C", 7, "", Some(GROUP)).await;
    f.crm_entity(FROM, "C", 12, "", Some(INTO)).await;
    // The CRM match is down, so only the re-point decides where the link lands.
    f.crm.answer(Err(wrapt_crm_api::CrmError::Unavailable));
    // B -> C is handled first.
    f.emit_directory_merged(
        "directory.organization.merged",
        "C-3",
        merged((INTO, "C-7"), (GROUP, "C-3"), Uuid::from_u128(0xac)),
    )
    .await;
    f.settle().await;
    // Then the parked A -> B.
    merge_company(&f).await;
    assert_eq!(
        rows(&f, id).await,
        vec![(
            "C-3".into(),
            "Kestrel Robotics Group".into(),
            Some("customer".into()),
            true,
            1,
            Some(GROUP)
        )]
    );
}

/// The same for a participant's person key.
#[tokio::test]
async fn a_parked_person_merge_replayed_after_a_later_merge_lands_on_the_final_survivor() {
    let f = Fx::new().await;
    f.crm.person("pat@northwind.example", "P-31", "Pat Kestrel");
    f.crm.answer(Ok(matches_with_persons(
        &[("P-31", "Pat Kestrel")],
        &[("C-1", "Northwind", Some(Relationship::Customer), 1)],
    )));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    let (a, b, c) = (
        Uuid::from_u128(0x31),
        Uuid::from_u128(0x09),
        Uuid::from_u128(0x04),
    );
    f.crm_entity(c, "P", 4, "Pat K. Example", None).await;
    f.crm_entity(b, "P", 9, "", Some(c)).await;
    f.crm_entity(a, "P", 31, "", Some(b)).await;
    // The CRM match is down, so only the re-point decides the person key.
    f.crm.answer(Err(wrapt_crm_api::CrmError::Unavailable));
    f.emit_directory_merged(
        "directory.person.merged",
        "P-4",
        merged((b, "P-9"), (c, "P-4"), Uuid::from_u128(0xac)),
    )
    .await;
    f.settle().await;
    f.emit_directory_merged("directory.person.merged", "P-9", person_merged())
        .await;
    f.settle().await;
    let refs: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT person_ref FROM meetings.participant WHERE meeting_id = $1 AND NOT internal",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(refs, vec![Some("P-4".into())]);
}

// ------------------------------------------------------------------------------ the moved-row log

type Move = (String, String, String, Value, Option<Value>);

/// What the merge `record` moved: `(table, row id, action, before, after)`.
async fn moves(f: &Fx, record: Uuid) -> Vec<Move> {
    sqlx::query_as(
        "SELECT table_name, row_id, action, before, after FROM meetings.merge_move \
         WHERE merge_record_id = $1 ORDER BY table_name, row_id",
    )
    .bind(record)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn move_count(f: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM meetings.merge_move")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn merge_move_logs_before_images_for_a_company_repoint() {
    let f = Fx::new().await;
    let id = on_c12(&f).await;
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        1,
    )])));
    merge_company(&f).await;
    assert_eq!(
        moves(&f, COMPANY_RECORD).await,
        vec![(
            "meeting_company".into(),
            "C-12".into(),
            "repointed".into(),
            json!({"company_ref": "C-12", "company_id": FROM}),
            Some(json!({"company_ref": "C-7", "company_id": INTO})),
        )]
    );
    let (meeting, entities): (Uuid, Vec<Uuid>) = sqlx::query_as(
        "SELECT meeting_id, entity_ids FROM meetings.merge_move WHERE merge_record_id = $1",
    )
    .bind(COMPANY_RECORD)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(meeting, id);
    assert_eq!(
        entities,
        vec![FROM, INTO],
        "the merged records, for legal holds"
    );
}

#[tokio::test]
async fn merge_move_logs_before_images_for_a_person_repoint() {
    let f = Fx::new().await;
    f.crm.person("pat@northwind.example", "P-31", "Pat Kestrel");
    f.crm.answer(Ok(matches_with_persons(
        &[("P-31", "Pat Kestrel")],
        &[("C-1", "Northwind", Some(Relationship::Customer), 1)],
    )));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    let participant: Uuid = sqlx::query_scalar(
        "SELECT id FROM meetings.participant WHERE meeting_id = $1 AND person_ref = 'P-31'",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    f.crm.answer(Ok(matches_with_persons(
        &[("P-9", "Pat K. Example")],
        &[("C-1", "Northwind", Some(Relationship::Customer), 1)],
    )));
    f.emit_directory_merged("directory.person.merged", "P-9", person_merged())
        .await;
    f.settle().await;
    assert_eq!(
        moves(&f, PERSON_RECORD).await,
        vec![(
            "participant".into(),
            participant.to_string(),
            "repointed".into(),
            json!({"person_ref": "P-31"}),
            Some(json!({"person_ref": "P-9"})),
        )]
    );
}

#[tokio::test]
async fn merge_move_logs_before_images_for_coalesced_company_rows() {
    let f = Fx::new().await;
    // Survivor C-7 (no relationship, 2 people) and loser C-12 (customer, primary, 1 person).
    let mut answer = matches(&[
        (
            "C-12",
            "Kestrel Robotics Ltd",
            Some(Relationship::Customer),
            1,
        ),
        ("C-7", "Kestrel Robotics", None, 2),
    ]);
    answer.primary_company = Some(super::support::crm::company("C-12", "Kestrel Robotics Ltd"));
    f.crm.answer(Ok(answer));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        3,
    )])));
    merge_company(&f).await;
    let log = moves(&f, COMPANY_RECORD).await;
    assert_eq!(log.len(), 2, "{log:?}");
    // The folded-in survivor: both rows' counts are in the log (its own before, the post-merge
    // sum after).
    let survivor = log.iter().find(|m| m.1 == "C-7+C-12").unwrap();
    assert_eq!(survivor.0, "meeting_company");
    assert_eq!(survivor.2, "coalesced");
    assert_eq!(
        survivor.3,
        json!({"company_id": null, "relationship": null, "is_primary": false, "participants": 2})
    );
    assert_eq!(
        survivor.4,
        Some(
            json!({"company_id": INTO, "relationship": "customer", "is_primary": true,
                    "participants": 3})
        )
    );
    // The deleted loser: the whole row.
    let loser = log.iter().find(|m| m.1 == "C-12").unwrap();
    assert_eq!(loser.2, "deleted");
    assert_eq!(
        loser.3,
        json!({"company_ref": "C-12", "company_id": null, "relationship": "customer",
               "is_primary": true, "participants": 1})
    );
    assert_eq!(loser.4, None);
    let meeting: Uuid = sqlx::query_scalar("SELECT meeting_id FROM meetings.merge_move LIMIT 1")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(meeting, id);
}

/// One company merge that touches two meetings logs one row per meeting link (review finding
/// M3): the merged-away company is linked to both meetings, and one of them also links the
/// survivor (a coalesced link). Each meeting's before-image is kept.
#[tokio::test]
async fn merge_move_logs_every_meeting_of_a_company() {
    let f = Fx::new().await;
    // Meeting 1 links the loser C-12 and the survivor C-7 (they will be coalesced).
    f.crm.answer(Ok(matches(&[
        (
            "C-12",
            "Kestrel Robotics Ltd",
            Some(Relationship::Customer),
            1,
        ),
        ("C-7", "Kestrel Robotics", None, 2),
    ])));
    f.cal(&Cal::new("evt1", START, END)).await;
    // Meeting 2 links the loser only (it will be repointed).
    f.crm.answer(Ok(matches(&[(
        "C-12",
        "Kestrel Robotics Ltd",
        Some(Relationship::Customer),
        1,
    )])));
    f.cal(&Cal::new("evt2", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z").meet("oth-defg-hij"))
        .await;
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        3,
    )])));
    merge_company(&f).await;
    let log: Vec<(Uuid, String, String)> = sqlx::query_as(
        "SELECT meeting_id, row_id, action FROM meetings.merge_move \
         WHERE merge_record_id = $1 ORDER BY action, meeting_id",
    )
    .bind(COMPANY_RECORD)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        log.len(),
        3,
        "a coalesced, a deleted and a repointed link: {log:?}"
    );
    let meetings: std::collections::BTreeSet<Uuid> = log.iter().map(|m| m.0).collect();
    assert_eq!(meetings.len(), 2, "both meetings are logged: {log:?}");
    let repointed = log.iter().find(|m| m.2 == "repointed").unwrap();
    let deleted = log.iter().find(|m| m.2 == "deleted").unwrap();
    assert_eq!((repointed.1.as_str(), deleted.1.as_str()), ("C-12", "C-12"));
    assert_ne!(repointed.0, deleted.0, "each in its own meeting");
}

/// A replayed event, a second event for the same merge record and a reconciler pass move nothing
/// twice and log nothing twice.
#[tokio::test]
async fn a_replayed_merge_logs_once() {
    let f = Fx::new().await;
    let _ = on_c12(&f).await;
    f.crm.answer(Ok(matches(&[(
        "C-7",
        "Kestrel Robotics",
        Some(Relationship::Customer),
        1,
    )])));
    merge_company(&f).await;
    let first = moves(&f, COMPANY_RECORD).await;
    assert_eq!(first.len(), 1);
    merge_company(&f).await;
    // The job itself run again for the same record (a reconciler pass enqueues it).
    f.emit_directory_merged("directory.organization.merged", "C-7", company_merged())
        .await;
    f.settle().await;
    assert_eq!(moves(&f, COMPANY_RECORD).await, first);
    assert_eq!(move_count(&f).await, 1);
}

/// The 90-day rule: rows older than the cutoff go, a row of a held merged record or meeting stays
/// until the hold is released.
#[tokio::test]
async fn merge_move_rows_expire_after_90_days_and_held_rows_stay() {
    let f = Fx::new().await;
    let meeting = f.calendar_meeting("kestrel", START).await;
    let held_entity = Uuid::now_v7();
    let other = Uuid::now_v7();
    let aged = |days: i64| {
        wrapt_core::Timestamp::from_jiff(
            f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * days),
        )
    };
    for (record, entities, age) in [
        (Uuid::now_v7(), vec![FROM, INTO], aged(100)),
        (Uuid::now_v7(), vec![held_entity, other], aged(100)),
        (Uuid::now_v7(), vec![FROM, INTO], aged(10)),
    ] {
        sqlx::query(
            "INSERT INTO meetings.merge_move \
               (merge_record_id, table_name, row_id, meeting_id, entity_ids, action, before, at) \
             VALUES ($1, 'meeting_company', 'C-12', $2, $3, 'repointed', '{}', \
                     $4)",
        )
        .bind(record)
        .bind(meeting)
        .bind(&entities)
        .bind(age)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let mut c = f.cutoffs();
    c.before.insert(
        "meetings.merge_move".to_owned(),
        wrapt_core::Timestamp::from_jiff(
            f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
        ),
    );
    c.holds = wrapt_privacy_api::LegalHolds::new([held_entity]);
    let report = f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "meetings.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 1);
    assert_eq!(
        move_count(&f).await,
        2,
        "the held row and the young row stay"
    );
    c.holds = wrapt_privacy_api::LegalHolds::empty();
    f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    assert_eq!(
        move_count(&f).await,
        1,
        "the released row goes, the young one stays"
    );
}

/// The expiry matches a log row by its whole key: two meetings of one merge with the same table
/// and `row_id` are two rows, and expiring the unheld one never takes the held meeting's row
/// (review finding M3: the old join ignored `meeting_id`).
#[tokio::test]
async fn merge_move_expiry_keeps_another_meetings_held_row() {
    let f = Fx::new().await;
    let unheld = f.calendar_meeting("kestrel", START).await;
    let held = f.calendar_meeting("osprey", START).await;
    assert_ne!(unheld, held);
    let record = Uuid::now_v7();
    let old = wrapt_core::Timestamp::from_jiff(
        f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 100),
    );
    for meeting in [unheld, held] {
        sqlx::query(
            "INSERT INTO meetings.merge_move \
               (merge_record_id, table_name, row_id, meeting_id, entity_ids, action, before, at) \
             VALUES ($1, 'meeting_company', 'C-12', $2, $3, 'repointed', '{}', $4)",
        )
        .bind(record)
        .bind(meeting)
        .bind(vec![FROM, INTO])
        .bind(old)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    let mut c = f.cutoffs();
    c.before.insert(
        "meetings.merge_move".to_owned(),
        wrapt_core::Timestamp::from_jiff(
            f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
        ),
    );
    c.holds = wrapt_privacy_api::LegalHolds::new([held]);
    let report = f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "meetings.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 1, "only the unheld meeting's row goes");
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT meeting_id FROM meetings.merge_move")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert_eq!(left, [held], "the held meeting's row stays");
}

// ----------------------------------------------------------------- one log row per fold (D6)

const LOSER_A: Uuid = Uuid::from_u128(0x0a01);
const LOSER_B: Uuid = Uuid::from_u128(0x0b02);
const RECORD_A: Uuid = Uuid::from_u128(0xa1);
const RECORD_B: Uuid = Uuid::from_u128(0xb2);

/// One meeting linked to `C-1`, `C-2` and the survivor `C-7`, each with its own counts and flags:
/// `C-1` primary, customer, 1 person; `C-2` 4 people; `C-7` 2 people.
async fn three_links(f: &Fx) -> Uuid {
    f.crm.answer(Ok(matches(&[
        ("C-1", "Alder Works", Some(Relationship::Customer), 1),
        ("C-2", "Birch Works", None, 4),
        ("C-7", "Kestrel Robotics", None, 2),
    ])));
    f.cal(&Cal::new("evt1", START, END)).await;
    let id = f.live_meetings().await[0];
    for (company, graph_id, primary) in
        [("C-1", Some(LOSER_A), true), ("C-2", Some(LOSER_B), false)]
    {
        sqlx::query(
            "UPDATE meetings.meeting_company SET company_id = $3, is_primary = $4 \
             WHERE meeting_id = $1 AND company_ref = $2",
        )
        .bind(id)
        .bind(company)
        .bind(graph_id)
        .bind(primary)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "UPDATE meetings.meeting_company SET is_primary = false \
         WHERE meeting_id = $1 AND company_ref = 'C-7'",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

/// Applies the merge of `from` into `C-7`; the re-match after it names the survivor as the fold
/// left it (3 people, customer) and `C-2` while that company is still on the meeting (a match
/// drops links it no longer names).
async fn merge_into_survivor(f: &Fx, from: (Uuid, &str), record: Uuid, c2_stays: bool) {
    let mut left = vec![("C-7", "Kestrel Robotics", Some(Relationship::Customer), 3)];
    if c2_stays {
        left.push(("C-2", "Birch Works", None, 4));
    }
    f.crm.answer(Ok(matches(&left)));
    f.emit_directory_merged(
        "directory.organization.merged",
        "C-7",
        merged(from, (INTO, "C-7"), record),
    )
    .await;
    f.settle().await;
}

/// Two companies folded into one survivor in one meeting: each fold has its own `coalesced` row,
/// keyed by the survivor and the loser, and the survivor row's images chain.
#[tokio::test]
async fn two_companies_folded_into_one_survivor_keep_separate_log_rows() {
    let f = Fx::new().await;
    let id = three_links(&f).await;
    merge_into_survivor(&f, (LOSER_A, "C-1"), RECORD_A, true).await;
    // The re-match rewrote `C-2`'s graph id; it is set again, as the graph holds it.
    sqlx::query("UPDATE meetings.meeting_company SET company_id = $2 WHERE meeting_id = $1 AND company_ref = 'C-2'")
        .bind(id)
        .bind(LOSER_B)
        .execute(f.test.admin())
        .await
        .unwrap();
    merge_into_survivor(&f, (LOSER_B, "C-2"), RECORD_B, false).await;
    let first = moves(&f, RECORD_A).await;
    let second = moves(&f, RECORD_B).await;
    let ids = |log: &[Move]| -> Vec<(String, String)> {
        log.iter().map(|m| (m.1.clone(), m.2.clone())).collect()
    };
    assert_eq!(
        ids(&first),
        vec![
            ("C-1".into(), "deleted".into()),
            ("C-7+C-1".into(), "coalesced".into())
        ],
        "{first:?}"
    );
    assert_eq!(
        ids(&second),
        vec![
            ("C-2".into(), "deleted".into()),
            ("C-7+C-2".into(), "coalesced".into())
        ],
        "{second:?}"
    );
    let coalesced_a = first.iter().find(|m| m.2 == "coalesced").unwrap();
    let coalesced_b = second.iter().find(|m| m.2 == "coalesced").unwrap();
    assert_eq!(
        coalesced_a.3,
        json!({"company_id": null, "relationship": null, "is_primary": false, "participants": 2})
    );
    // The re-match between the two merges rewrites the survivor's graph id, so the chain is
    // compared on the columns a fold changes.
    let (after_a, before_b) = (coalesced_a.4.clone().unwrap(), &coalesced_b.3);
    for column in ["relationship", "is_primary", "participants"] {
        assert_eq!(
            before_b[column], after_a[column],
            "the second fold starts from the first fold's result ({column})"
        );
    }
    assert_eq!(coalesced_b.4.as_ref().unwrap()["participants"], 7);
    let deleted_a = first.iter().find(|m| m.2 == "deleted").unwrap();
    let deleted_b = second.iter().find(|m| m.2 == "deleted").unwrap();
    assert_eq!(
        deleted_a.3,
        json!({"company_ref": "C-1", "company_id": LOSER_A, "relationship": "customer",
               "is_primary": true, "participants": 1})
    );
    assert_eq!(
        deleted_b.3,
        json!({"company_ref": "C-2", "company_id": LOSER_B, "relationship": null,
               "is_primary": false, "participants": 4})
    );
}

/// One merge matching two link rows of one meeting (one by its key, one by its graph id) folds
/// both into the survivor and logs each fold.
#[tokio::test]
async fn two_loser_rows_of_one_merge_keep_separate_log_rows() {
    let f = Fx::new().await;
    let id = three_links(&f).await;
    // `C-2` is another key of the merged-away company: same graph id as `C-1`.
    sqlx::query(
        "UPDATE meetings.meeting_company SET company_id = $2 \
         WHERE meeting_id = $1 AND company_ref = 'C-2'",
    )
    .bind(id)
    .bind(LOSER_A)
    .execute(f.test.admin())
    .await
    .unwrap();
    merge_into_survivor(&f, (LOSER_A, "C-1"), RECORD_A, false).await;
    let log = moves(&f, RECORD_A).await;
    let ids: Vec<(&str, &str)> = log.iter().map(|m| (m.1.as_str(), m.2.as_str())).collect();
    assert_eq!(
        ids,
        vec![
            ("C-1", "deleted"),
            ("C-2", "deleted"),
            ("C-7+C-1", "coalesced"),
            ("C-7+C-2", "coalesced"),
        ],
        "{log:?}"
    );
    assert_eq!(
        rows(&f, id).await.len(),
        1,
        "only the survivor's link is left"
    );
}

/// Expiring one merge's rows leaves another merge's rows of the same survivor row alone.
#[tokio::test]
async fn expiring_one_merge_keeps_the_others_rows() {
    let f = Fx::new().await;
    let _ = three_links(&f).await;
    merge_into_survivor(&f, (LOSER_A, "C-1"), RECORD_A, true).await;
    merge_into_survivor(&f, (LOSER_B, "C-2"), RECORD_B, false).await;
    assert_eq!(move_count(&f).await, 4);
    let old = wrapt_core::Timestamp::from_jiff(
        f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 100),
    );
    sqlx::query("UPDATE meetings.merge_move SET at = $2 WHERE merge_record_id = $1")
        .bind(RECORD_A)
        .bind(old)
        .execute(f.test.admin())
        .await
        .unwrap();
    let mut c = f.cutoffs();
    c.before.insert(
        "meetings.merge_move".to_owned(),
        wrapt_core::Timestamp::from_jiff(
            f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * 90),
        ),
    );
    let report = f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
    let line = report
        .entries
        .iter()
        .find(|e| e.rule == "meetings.merge_move")
        .expect("the rule is reported");
    assert_eq!(line.deleted, 2, "the first merge's two rows");
    assert!(moves(&f, RECORD_A).await.is_empty());
    assert_eq!(
        moves(&f, RECORD_B).await.len(),
        2,
        "the other merge keeps both"
    );
}

/// A fold applied again (a redelivered event, a reconciler pass) logs nothing new.
#[tokio::test]
async fn a_replayed_fold_logs_nothing_twice() {
    let f = Fx::new().await;
    let _ = three_links(&f).await;
    merge_into_survivor(&f, (LOSER_A, "C-1"), RECORD_A, true).await;
    merge_into_survivor(&f, (LOSER_B, "C-2"), RECORD_B, false).await;
    let (a, b) = (moves(&f, RECORD_A).await, moves(&f, RECORD_B).await);
    merge_into_survivor(&f, (LOSER_A, "C-1"), RECORD_A, true).await;
    merge_into_survivor(&f, (LOSER_B, "C-2"), RECORD_B, false).await;
    assert_eq!(
        (moves(&f, RECORD_A).await, moves(&f, RECORD_B).await),
        (a, b)
    );
    assert_eq!(move_count(&f).await, 4);
}
