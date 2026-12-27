//! The back-fill of the Directory from the CRM (ADR-0126 section 4, plan DR3 task 7): rows the
//! previous binary wrote (no mirror) reach the Directory through the same helpers, in batches
//! with a cursor, idempotently, and the Directory is told when the copy is complete.

use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use uuid::Uuid;
use wrapt_crm::CrmDirectoryBackfill;
use wrapt_crm_api::FeedOutcome;

use crate::directory_dual_write::{assert_merges_mirror, assert_mirrors, product_account_fact};
use crate::signals_rules::apply;
use crate::support::{Fx, member_in, pii_admin};

const DIRECTORY_TABLES: &str = "directory.person, directory.organization, directory.account, \
     directory.identifier, directory.identifier_assertion, directory.relation, \
     directory.relation_assertion, directory.attribute, directory.merge_record, directory.decision";

/// Everything the Directory keeps about the mirrored rows, one hash per table, with ids and
/// timestamps, so a rewrite of an unchanged row shows.
async fn hashes(fx: &Fx) -> Vec<String> {
    let mut out = Vec::new();
    for table in [
        "person",
        "organization",
        "account",
        "identifier",
        "identifier_assertion",
        "relation",
        "relation_assertion",
        "merge_record",
    ] {
        let sql = format!(
            "SELECT md5(coalesce(string_agg(to_jsonb(t)::text, '|' ORDER BY to_jsonb(t)::text), '')) \
             FROM directory.{table} t"
        );
        out.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
        );
    }
    out
}

/// CRM rows in two projects, merged, trashed and erased people and companies, addresses, domains,
/// affiliations, product accounts and links; then the Directory is emptied, as if the previous
/// binary had written all of it.
async fn world() -> (Fx, i64) {
    let fx = Fx::new().await;
    let (a, b) = fx.two_projects().await;
    fx.project_created(a, "halcyon", "USD").await;
    fx.project_created(b, "meridian", "USD").await;
    fx.drain().await;
    let cx = fx.cx(pii_admin(1));
    for (name, site) in [
        ("Kestrel Robotics", "kestrel-robotics.example"),
        ("Kestrel Duplicate", "kestrel-dup.example"),
        ("Orbit Labs", "orbit.example"),
        ("Trash Co", "trash.example"),
    ] {
        fx.service
            .create_company(
                &cx,
                cmd_in(
                    json!({"name": name, "website": site, "domains": [site]}),
                    None,
                ),
            )
            .await
            .unwrap();
    }
    fx.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    for (name, email, company) in [
        ("Ada Example", "ada@kestrel-robotics.example", "C-1"),
        ("Ada E. Example", "ada@kestrel-dup.example", "C-2"),
        ("Orbit Person", "op@orbit.example", "C-3"),
        ("Trash Person", "tp@trash.example", "C-4"),
        ("Erase Me", "erase@orbit.example", "C-3"),
    ] {
        fx.service
            .add_contact(
                &cx,
                company,
                cmd_in(
                    json!({"person": {"full_name": name, "emails": [{"email": email}]},
                    "is_primary_contact": true}),
                    None,
                ),
            )
            .await
            .unwrap();
    }
    assert_eq!(
        apply(&fx, product_account_fact(1, None)).await,
        FeedOutcome::Applied
    );
    assert_eq!(
        apply(&fx, product_account_fact(2, Some("orbit.example"))).await,
        FeedOutcome::Applied
    );
    fx.service
        .merge_person(&cx, "P-2", cmd_in(json!({"into": "P-1"}), None), None)
        .await
        .unwrap();
    fx.service
        .merge_company(&cx, "C-2", cmd_in(json!({"into": "C-1"}), None), None)
        .await
        .unwrap();
    fx.service.delete_company(&cx, "C-4", None).await.unwrap();
    fx.service
        .create_company(
            &fx.cx(member_in(1, &[a, b])),
            cmd_in(
                json!({"name": "Halcyon Only", "domains": ["halcyon-only.example"]}),
                Some("halcyon"),
            ),
        )
        .await
        .unwrap();
    fx.service
        .create_person(
            &fx.cx(wrapt_testing_principal(a, b)),
            cmd_in(
                json!({"full_name": "Hal Example", "emails": [{"email": "hal@halcyon-only.example"}]}),
                Some("halcyon"),
            ),
        )
        .await
        .unwrap();
    wrapt_crm::privacy(fx.deps.clone())
        .erase(
            &fx.system_cx(),
            &wrapt_crm_api::SubjectIdentifiers {
                emails: Vec::new(),
                person_refs: vec!["P-5".to_owned()],
            },
            wrapt_crm_api::EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "dual-written").await;
    // Trashed by the previous binary, no mirror.
    sqlx::query("UPDATE crm.person SET deleted_at = $1 WHERE full_name = 'Trash Person'")
        .bind(fx.system_cx().now())
        .execute(fx.test.admin())
        .await
        .unwrap();
    wipe(&fx).await;
    let total = total_rows(&fx).await;
    (fx, total)
}

fn cmd_in<T: serde::de::DeserializeOwned>(mut body: serde_json::Value, project: Option<&str>) -> T {
    if let Some(project) = project {
        body["project"] = json!(project);
    }
    crate::support::cmd(body)
}

fn wrapt_testing_principal(a: Uuid, b: Uuid) -> wrapt_core::principal::Principal {
    member_in(1, &[a, b]).with_data_classes(wrapt_core::principal::DataClassSet::from_iter([
        wrapt_core::principal::DataClass::CrmPii,
    ]))
}

/// The Directory as the previous binary left it: no mirror rows, nothing complete.
async fn wipe(fx: &Fx) {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "TRUNCATE {DIRECTORY_TABLES} CASCADE"
    )))
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE directory.sync_state SET backfill_completed_at = NULL, last_drift_at = NULL, \
         last_drift_full_at = NULL, last_drift_count = NULL",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM crm.directory_backfill")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

/// What a full pass handles: people, companies, product accounts and merge records.
async fn total_rows(fx: &Fx) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM crm.person) + (SELECT count(*) FROM crm.company) \
         + (SELECT count(*) FROM crm.product_account) + (SELECT count(*) FROM crm.merge_record)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

async fn completed(fx: &Fx) -> bool {
    sqlx::query_scalar("SELECT backfill_completed_at IS NOT NULL FROM directory.sync_state")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn backfill_copies_everything() {
    let (fx, total) = world().await;
    assert!(total >= 12, "the fixture is not trivial: {total}");
    let empty: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.person")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(empty, 0);

    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    let progress = job.run(&fx.system_cx(), 2, || false).await.unwrap();
    assert!(progress.done);
    assert_eq!(progress.rows.cast_signed(), total);
    assert_mirrors(&fx, "after the back-fill").await;
    assert_merges_mirror(&fx, "after the back-fill").await;
    let states: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT status FROM directory.person UNION \
         SELECT DISTINCT status FROM directory.organization ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    for wanted in ["active", "erased", "merged", "trashed"] {
        assert!(states.iter().any(|s| s == wanted), "{wanted} in {states:?}");
    }
    let projects: i64 =
        sqlx::query_scalar("SELECT count(DISTINCT project_id) FROM directory.person")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert!(projects >= 2, "rows of two projects");
    let leaked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.merge_record m JOIN directory.person p ON p.id IN (m.from_id, m.into_id) \
         WHERE p.status = 'erased' AND m.snapshot <> '{\"redacted\": true}'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        leaked, 0,
        "an erased person's merge snapshot stays redacted"
    );
}

#[tokio::test]
async fn backfill_resumes_after_crash() {
    let (fx, total) = world().await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    // The run is cancelled before its fourth batch: the first three stay committed.
    let asked = AtomicU64::new(0);
    let first = job
        .run(&fx.system_cx(), 2, || {
            asked.fetch_add(1, Ordering::SeqCst) >= 3
        })
        .await
        .unwrap();
    assert!(!first.done);
    assert_eq!(first.batches, 3);
    assert!(!completed(&fx).await, "not complete after a cancel");
    let cursors: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM crm.directory_backfill WHERE after_id IS NOT NULL OR done_at IS NOT NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(cursors >= 1, "the cursor was saved with the batches");

    let second = job.run(&fx.system_cx(), 2, || false).await.unwrap();
    assert!(second.done);
    assert_eq!(
        first.rows + second.rows,
        total.cast_unsigned(),
        "the batches before the cancel were not done again"
    );
    assert_mirrors(&fx, "after the resume").await;
    assert_merges_mirror(&fx, "after the resume").await;
    assert!(completed(&fx).await);
}

#[tokio::test]
async fn backfill_idempotent() {
    let (fx, _) = world().await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    job.run(&fx.system_cx(), 3, || false).await.unwrap();
    let before = hashes(&fx).await;
    // Forget the cursor and go over everything again: no row changes.
    sqlx::query("DELETE FROM crm.directory_backfill")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = job.run(&fx.system_cx(), 3, || false).await.unwrap();
    assert!(again.done && again.rows > 0);
    assert_eq!(hashes(&fx).await, before, "a second pass rewrites nothing");
    assert_mirrors(&fx, "second pass").await;
}

#[tokio::test]
async fn backfill_marks_complete() {
    let (fx, _) = world().await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    assert!(!completed(&fx).await);
    let cancelled = job.run(&fx.system_cx(), 2, || true).await.unwrap();
    assert!(!cancelled.done && cancelled.rows == 0);
    assert!(!completed(&fx).await);
    job.run(&fx.system_cx(), 2, || false).await.unwrap();
    assert!(completed(&fx).await);
    let at: Option<String> =
        sqlx::query_scalar("SELECT backfill_completed_at::text FROM directory.sync_state")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    // A run after completion does nothing, and does not move the mark.
    let after = job.run(&fx.system_cx(), 2, || false).await.unwrap();
    assert!(after.done && after.rows == 0 && after.batches == 0);
    let same: Option<String> =
        sqlx::query_scalar("SELECT backfill_completed_at::text FROM directory.sync_state")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(at, same);
}

#[tokio::test]
async fn backfill_repairs_drift() {
    let (fx, _) = world().await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    job.run(&fx.system_cx(), 5, || false).await.unwrap();
    // The previous binary writes without the mirror (a rollback): drift.
    sqlx::query("UPDATE crm.company SET name = 'Renamed By The Old Binary' WHERE number = 3")
        .execute(fx.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.person_email WHERE email = 'op@orbit.example'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    // Nothing reports it yet: a finished back-fill with a clean record stays finished.
    let quiet = job.run(&fx.system_cx(), 5, || false).await.unwrap();
    assert_eq!(quiet.rows, 0);
    // A full drift run after the completion found it.
    sqlx::query("UPDATE directory.sync_state SET last_drift_full_at = now(), last_drift_count = 2")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let repair = job.run(&fx.system_cx(), 5, || false).await.unwrap();
    assert!(repair.done && repair.rows > 0);
    assert_mirrors(&fx, "after the repair").await;
    assert_merges_mirror(&fx, "after the repair").await;
    // And it is finished again: the drift was found before this completion.
    let after = job.run(&fx.system_cx(), 5, || false).await.unwrap();
    assert_eq!(after.rows, 0);
}

/// A hard delete by the previous binary during a rollback (it does not dual-write) leaves
/// Directory entities the CRM no longer has. The back-fill removes them in a pass of its own,
/// in the same transaction as each page, so the drift checker finds nothing afterwards.
#[tokio::test]
async fn backfill_removes_orphans() {
    let (fx, _) = world().await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    job.run(&fx.system_cx(), 3, || false).await.unwrap();
    assert_mirrors(&fx, "before the hard delete").await;

    let person: Uuid = sqlx::query_scalar("SELECT id FROM crm.person WHERE number = 3")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let company: Uuid = sqlx::query_scalar("SELECT id FROM crm.company WHERE number = 3")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    let account_key: String = sqlx::query_scalar(
        "SELECT namespace || ':' || account_id FROM crm.product_account ORDER BY namespace, account_id LIMIT 1",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    // What the previous binary's purge deletes: the rows, without a word to the Directory.
    let mut tx = fx.test.admin().begin().await.unwrap();
    for sql in [
        "SET LOCAL session_replication_role = replica",
        "DELETE FROM crm.affiliation WHERE person_id = $1 OR company_id = $2",
        "DELETE FROM crm.person_email WHERE person_id = $1",
        "DELETE FROM crm.company_domain WHERE company_id = $2",
        "DELETE FROM crm.company_account WHERE company_id = $2",
        "DELETE FROM crm.person WHERE id = $1",
        "DELETE FROM crm.company WHERE id = $2",
    ] {
        sqlx::query(sql)
            .bind(person)
            .bind(company)
            .execute(&mut *tx)
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    sqlx::query("DELETE FROM crm.product_account WHERE namespace || ':' || account_id = $1")
        .bind(&account_key)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let orphans: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM directory.person WHERE id = $1) \
         + (SELECT count(*) FROM directory.organization WHERE id = $2) \
         + (SELECT count(*) FROM directory.account WHERE external_key = $3)",
    )
    .bind(person)
    .bind(company)
    .bind(&account_key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(orphans, 3, "the Directory still has what the CRM lost");

    // The roll-forward repair: a full drift check found differences, so the pass starts again.
    sqlx::query("DELETE FROM crm.directory_backfill")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let again = job.run(&fx.system_cx(), 3, || false).await.unwrap();
    assert!(again.done);
    let left: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM directory.person WHERE id = $1) \
         + (SELECT count(*) FROM directory.organization WHERE id = $2) \
         + (SELECT count(*) FROM directory.account WHERE external_key = $3) \
         + (SELECT count(*) FROM directory.identifier WHERE entity_id IN ($1, $2)) \
         + (SELECT count(*) FROM directory.relation WHERE from_id IN ($1, $2) OR to_id IN ($1, $2))",
    )
    .bind(person)
    .bind(company)
    .bind(&account_key)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        left, 0,
        "the orphans are gone with their identifiers and relations"
    );
    assert_mirrors(&fx, "after the orphan sweep").await;
}

/// One company with two contacts, the second merged into the first; the Directory holds all of
/// it through the dual-write.
async fn small_world() -> Fx {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .create_company(
            &cx,
            cmd_in(
                json!({"name": "Kestrel Robotics", "website": "kestrel-robotics.example",
                       "domains": ["kestrel-robotics.example"]}),
                None,
            ),
        )
        .await
        .unwrap();
    for (name, email) in [
        ("Ada Example", "ada@kestrel-robotics.example"),
        ("Ada E. Example", "ada.e@kestrel-robotics.example"),
    ] {
        fx.service
            .add_contact(
                &cx,
                "C-1",
                cmd_in(
                    json!({"person": {"full_name": name, "emails": [{"email": email}]},
                           "title": "Chief Plumber"}),
                    None,
                ),
            )
            .await
            .unwrap();
    }
    fx.service
        .merge_person(&cx, "P-2", cmd_in(json!({"into": "P-1"}), None), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "dual-written").await;
    fx
}

/// The previous release erased a person (and the merged closure) without a word to the
/// Directory; the back-fill that follows must leave no plaintext identifier, current or
/// closed, and no unredacted merge snapshot of those people.
#[tokio::test]
async fn backfill_erases_what_the_previous_release_erased() {
    let fx = small_world().await;
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM crm.person ORDER BY number")
        .fetch_all(fx.test.admin())
        .await
        .unwrap();
    // What `service/privacy.rs::erase_person` does, without the mirror.
    for sql in [
        "UPDATE crm.person SET status = 'erased', full_name = NULL, phone = NULL, \
         linkedin_url = NULL, title = NULL, custom = '{}', version = version + 1 WHERE id = ANY($1)",
        "DELETE FROM crm.person_email WHERE person_id = ANY($1)",
        "DELETE FROM crm.affiliation WHERE person_id = ANY($1)",
        "DELETE FROM crm.merge_record WHERE entity = 'person' AND (from_id = ANY($1) OR into_id = ANY($1))",
    ] {
        sqlx::query(sql)
            .bind(&ids)
            .execute(fx.test.admin())
            .await
            .unwrap_or_else(|e| panic!("{sql}: {e}"));
    }
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    let progress = job.run(&fx.system_cx(), 2, || false).await.unwrap();
    assert!(progress.done);
    let identifiers: i64 =
        sqlx::query_scalar("SELECT count(*) FROM directory.identifier WHERE entity_id = ANY($1)")
            .bind(&ids)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(
        identifiers, 0,
        "no identifier row, current or closed, is left"
    );
    let snapshots: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.merge_record WHERE (from_id = ANY($1) OR into_id = ANY($1)) \
         AND snapshot <> '{\"redacted\": true}'",
    )
    .bind(&ids)
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        snapshots, 0,
        "the merge snapshots of the erased are redacted"
    );
    let text: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.merge_record m WHERE to_jsonb(m)::text \
         ~* '(ada@|ada\\.e@|chief plumber|ada example)'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(text, 0);
    assert_mirrors(&fx, "after the erased back-fill").await;
}

/// A company merge whose snapshot (in the CRM) holds the contact's affiliation and title: the
/// Directory's copy holds only what the Directory itself holds about the two companies, so a
/// contact's name, address and title never land in `directory.merge_record`, before or after the
/// contact's erasure. The person export lists the merges the person is an endpoint of.
#[tokio::test]
async fn company_merge_snapshots_hold_no_contact_data() {
    use wrapt_privacy_api::{
        EraseMode, ExportBundle, LegalHolds, PrivacyCtx, PrivacyHandler, SubjectIdentifiers,
        SubjectKind,
    };
    let fx = small_world().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .create_company(
            &cx,
            cmd_in(
                json!({"name": "Kestrel Duplicate", "website": "kestrel-dup.example",
                       "domains": ["kestrel-dup.example"]}),
                None,
            ),
        )
        .await
        .unwrap();
    fx.service
        .add_contact(
            &cx,
            "C-2",
            cmd_in(
                json!({"person": {"full_name": "Dee Example", "emails": [{"email": "dee@kestrel-dup.example"}]},
                       "title": "Head Of Pipes"}),
                None,
            ),
        )
        .await
        .unwrap();
    fx.service
        .merge_company(&cx, "C-2", cmd_in(json!({"into": "C-1"}), None), None)
        .await
        .unwrap();
    assert_mirrors(&fx, "company merge").await;
    assert_merges_mirror(&fx, "company merge").await;
    let personal = "(dee@|dee example|head of pipes)";
    let count = |pattern: &'static str| {
        let fx = &fx;
        async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM directory.merge_record m WHERE to_jsonb(m)::text ~* $1",
            )
            .bind(pattern)
            .fetch_one(fx.test.admin())
            .await
            .unwrap()
        }
    };
    assert_eq!(
        count(personal).await,
        0,
        "no contact data in a company merge snapshot"
    );
    let companies: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM directory.merge_record WHERE entity = 'organization' \
         AND snapshot::text ~* 'kestrel'",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        companies, 1,
        "the Directory's own fields stay in the snapshot"
    );

    let pcx = PrivacyCtx::system("directory", fx.clock.clone(), LegalHolds::empty(), None);
    let handler = wrapt_directory::DirectoryPrivacyHandler::new(fx.test.db().clone());
    let mut subject = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    subject.person_refs = vec!["P-1".to_owned()];
    let bundle: ExportBundle = handler.export(&pcx, &subject).await.unwrap();
    let merges = bundle
        .sections
        .iter()
        .find(|s| s.store == "directory.merge_record")
        .expect("the export lists the person's merge records");
    assert_eq!(merges.rows.len(), 1);

    // The contact is erased: the snapshots still hold nothing of them.
    handler
        .erase(
            &pcx,
            &{
                let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
                s.person_refs = vec!["P-3".to_owned()];
                s
            },
            EraseMode::Delete,
        )
        .await
        .unwrap();
    assert_eq!(count(personal).await, 0);
}

/// The Directory's merge record keeps the CRM record's merge time and undo window; a record
/// already past the 90 days is not copied (it would be deleted by the next sweep anyway).
#[tokio::test]
async fn backfill_keeps_the_crm_merge_time_and_skips_expired_records() {
    let fx = small_world().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .create_company(
            &cx,
            cmd_in(
                json!({"name": "Kestrel Duplicate", "domains": ["kestrel-dup.example"]}),
                None,
            ),
        )
        .await
        .unwrap();
    fx.service
        .merge_company(&cx, "C-2", cmd_in(json!({"into": "C-1"}), None), None)
        .await
        .unwrap();
    let now = fx.system_cx().now();
    // The person merge is 100 days old, the company merge 10.
    for (entity, days) in [("person", 100), ("company", 10)] {
        sqlx::query(
            "UPDATE crm.merge_record SET at = $2::timestamptz - make_interval(days => $3) \
             WHERE entity = $1",
        )
        .bind(entity)
        .bind(now)
        .bind(days)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    wipe(&fx).await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    assert!(job.run(&fx.system_cx(), 2, || false).await.unwrap().done);
    let rows: Vec<(String, bool, bool)> = sqlx::query_as(
        "SELECT d.entity, d.at = c.at, d.undo_until = c.at + interval '90 days' \
         FROM directory.merge_record d JOIN crm.merge_record c ON c.id = d.id ORDER BY 1",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![("organization".to_owned(), true, true)],
        "the expired person record is skipped; the other keeps the CRM's time and window"
    );
    let all: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.merge_record")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(all, 1);
}

/// An account that was only linked by hand has no product-account row: the orphan sweep keeps it
/// (and its `billed_as` relation), because the link names it.
#[tokio::test]
async fn backfill_keeps_manually_linked_accounts() {
    let fx = small_world().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .link_account(
            &cx,
            "C-1",
            cmd_in(json!({"account_ref": "quince:ws-9"}), None),
        )
        .await
        .unwrap();
    assert_mirrors(&fx, "manual link").await;
    let feed: i64 = sqlx::query_scalar("SELECT count(*) FROM crm.product_account")
        .fetch_one(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(feed, 0, "no product-account row for the link");
    // A pass over a Directory that already has everything (the repair after a drift).
    sqlx::query("DELETE FROM crm.directory_backfill")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    assert!(job.run(&fx.system_cx(), 2, || false).await.unwrap().done);
    let (accounts, billed): (i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM directory.account WHERE external_key = 'quince:ws-9'), \
         (SELECT count(*) FROM directory.relation WHERE kind = 'billed_as' AND valid_to IS NULL)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!((accounts, billed), (1, 1), "the account and its link stay");
    assert_mirrors(&fx, "after the back-fill").await;
}

/// A merged into B, then B into C: the CRM flattens A to point at C. Replaying the merge history
/// into a fresh Directory must not undo that: the records are history, the redirects come from
/// the entities' own snapshots.
#[tokio::test]
async fn backfill_keeps_flattened_redirects_after_chained_merges() {
    let fx = Fx::new().await;
    let cx = fx.cx(pii_admin(1));
    for (name, site) in [
        ("Alpha Co", "alpha-co.example"),
        ("Beta Co", "beta-co.example"),
        ("Gamma Co", "gamma-co.example"),
    ] {
        fx.service
            .create_company(&cx, cmd_in(json!({"name": name, "domains": [site]}), None))
            .await
            .unwrap();
    }
    for (n, name) in ["Ann", "Bob", "Cat"].into_iter().enumerate() {
        fx.service
            .add_contact(
                &cx,
                "C-3",
                cmd_in(
                    json!({"person": {"full_name": format!("{name} Example"),
                    "emails": [{"email": format!("{}@gamma-co.example", name.to_lowercase())}]}}),
                    None,
                ),
            )
            .await
            .unwrap_or_else(|e| panic!("{n}: {e:?}"));
    }
    for (from, into) in [("P-1", "P-2"), ("P-2", "P-3")] {
        fx.service
            .merge_person(&cx, from, cmd_in(json!({"into": into}), None), None)
            .await
            .unwrap();
    }
    for (from, into) in [("C-1", "C-2"), ("C-2", "C-3")] {
        fx.service
            .merge_company(&cx, from, cmd_in(json!({"into": into}), None), None)
            .await
            .unwrap();
    }
    assert_mirrors(&fx, "live").await;
    wipe(&fx).await;
    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    assert!(job.run(&fx.system_cx(), 2, || false).await.unwrap().done);
    assert_mirrors(&fx, "after the back-fill").await;
    assert_merges_mirror(&fx, "after the back-fill").await;
    let (person, company): (bool, bool) = sqlx::query_as(
        "SELECT (SELECT merged_into = (SELECT id FROM directory.person WHERE number = 3) \
                 FROM directory.person WHERE number = 1), \
                (SELECT merged_into = (SELECT id FROM directory.organization WHERE number = 3) \
                 FROM directory.organization WHERE number = 1)",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(
        person && company,
        "A still points at C (person {person}, company {company})"
    );
}

/// A back-fill batch that has read a person must not write that snapshot over a later committed
/// live change. The batch locks the rows it reads (`FOR UPDATE SKIP LOCKED`), so a live writer
/// of such a row waits for the batch to commit and then writes its own, newer state.
///
/// The interleaving is forced: P-1's Directory row is stale and held by the test, so the batch
/// reads both people, then waits on P-1's write; while it waits, a live rename of P-2 runs.
#[tokio::test]
async fn backfill_does_not_overwrite_a_live_change_committed_after_its_read() {
    use std::time::Duration;
    let fx = small_world().await;
    let cx = fx.cx(pii_admin(1));
    fx.service
        .add_contact(
            &cx,
            "C-1",
            cmd_in(
                json!({"person": {"full_name": "Bo Example", "emails": [{"email": "bo@kestrel-robotics.example"}]}}),
                None,
            ),
        )
        .await
        .unwrap();
    // P-3 is the live one; P-1 gets a change the Directory has not seen (previous release).
    sqlx::query("UPDATE crm.person SET full_name = 'Ada Renamed Offline' WHERE number = 1")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let mut hold = fx.test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM directory.person WHERE number = 1 FOR UPDATE")
        .execute(&mut *hold)
        .await
        .unwrap();

    let job = CrmDirectoryBackfill::new(fx.deps.clone());
    let system = fx.system_cx();
    let backfill = tokio::spawn(async move { job.run(&system, 10, || false).await });
    let mut waiting = 0_i64;
    for _ in 0..200 {
        waiting = sqlx::query_scalar("SELECT count(*) FROM pg_locks WHERE NOT granted")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(waiting > 0, "the batch waits on the held Directory row");

    let service = fx.service.clone();
    let live_cx = fx.cx(pii_admin(1));
    let live = tokio::spawn(async move {
        service
            .update_person(
                &live_cx,
                "P-3",
                cmd_in(json!({"full_name": "Bo Renamed Live"}), None),
                None,
            )
            .await
    });
    // Either the live writer commits at once (no lock: the batch then overwrites it) or it
    // waits for the batch; give it time to show which.
    tokio::time::sleep(Duration::from_millis(500)).await;
    hold.rollback().await.unwrap();
    assert!(
        backfill.await.unwrap().unwrap().done,
        "the back-fill finishes"
    );
    live.await.unwrap().unwrap();
    assert_mirrors(&fx, "after the back-fill and the live rename").await;
    let name: Option<String> =
        sqlx::query_scalar("SELECT display_name FROM directory.person WHERE number = 3")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    assert_eq!(name.as_deref(), Some("Bo Renamed Live"));
}
