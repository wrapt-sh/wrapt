//! The drift checker (ADR-0126 section 4, plan DR3 task 8): it reads the CRM through the port,
//! compares it with the Directory's rows, reports a count and never repairs. Needs
//! `WRAPT_TEST_DATABASE_URL`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use wrapt_core::Ctx;
use wrapt_crm_api::{CreateCompany, CreatePerson};
use wrapt_directory::{DirectoryReader, DriftMode};
use wrapt_directory_api::{
    AccountUpsert, DirectoryError, DirectoryReads, MirrorSelect, MirrorSource, OrganizationMirror,
    PersonMirror,
};

use crate::support::{self, TestApp};

async fn app() -> (TestApp, Ctx) {
    let t = support::app_with(Vec::new()).await;
    support::sync_jobs(&t).await;
    let cx = Ctx::system("directory.tests", t.app.platform.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    (t, cx)
}

/// `people` people and `companies` companies through the CRM's service (so they are mirrored),
/// and `accounts` product accounts the way the previous binary left them: in the CRM only.
async fn populate(t: &TestApp, cx: &Ctx, people: usize, companies: usize, accounts: usize) {
    let service = wrapt_app::modules::crm::service(&t.app.platform);
    for n in 0..companies {
        let body: CreateCompany = serde_json::from_value(json!({
            "name": format!("Company {n}"), "domains": [format!("company{n}.example")]
        }))
        .unwrap();
        service.create_company(cx, body).await.unwrap();
    }
    for n in 0..people {
        let body: CreatePerson = serde_json::from_value(json!({
            "full_name": format!("Person {n}"),
            "emails": [{"email": format!("person{n}@company{}.example", n % companies.max(1))}]
        }))
        .unwrap();
        service.create_person(cx, body).await.unwrap();
    }
    for n in 0..accounts {
        sqlx::query(
            "INSERT INTO crm.product_account (namespace, account_id, name) VALUES ('quince', $1, $2)",
        )
        .bind(format!("ws-{n}"))
        .bind(format!("Workspace {n}"))
        .execute(t.test.admin())
        .await
        .unwrap();
    }
}

/// The Directory's rows as one hash per table (not `sync_state`).
async fn directory_hashes(t: &TestApp) -> Vec<String> {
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
        "decision",
    ] {
        let sql = format!(
            "SELECT md5(coalesce(string_agg(to_jsonb(t)::text, '|' ORDER BY to_jsonb(t)::text), '')) \
             FROM directory.{table} t"
        );
        out.push(
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .fetch_one(t.test.admin())
                .await
                .unwrap(),
        );
    }
    out
}

async fn backfill(t: &TestApp, cx: &Ctx) {
    let job = wrapt_app::modules::crm::directory_backfill(&t.app.platform);
    assert!(job.run(cx, 7, || false).await.unwrap().done);
}

#[tokio::test]
async fn drift_detects_n1_write() {
    let (t, cx) = app().await;
    populate(&t, &cx, 6, 3, 0).await;
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    let clean = drift.check(&cx, DriftMode::Full).await.unwrap();
    assert_eq!(
        (clean.drift, clean.full),
        (0, true),
        "dual-written rows agree"
    );
    assert!(clean.checked >= 9);

    // The previous binary's code path: writes to `crm.*` that skip the handle.
    for sql in [
        "UPDATE crm.company SET name = 'Renamed' WHERE number = 1",
        "UPDATE crm.person SET full_name = 'Renamed Person' WHERE number = 1",
        "DELETE FROM crm.person_email WHERE email = 'person2@company2.example'",
        "INSERT INTO crm.product_account (namespace, account_id, name) VALUES ('quince', 'ws-new', 'New')",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    // A purge by the previous binary: a person gone from the CRM, still in the Directory.
    sqlx::query(
        "DELETE FROM crm.person_email WHERE person_id = (SELECT id FROM crm.person WHERE number = 6)",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM crm.affiliation WHERE person_id = (SELECT id FROM crm.person WHERE number = 6)")
        .execute(t.test.admin())
        .await
        .unwrap();
    sqlx::query("DELETE FROM crm.person WHERE number = 6")
        .execute(t.test.admin())
        .await
        .unwrap();

    let before = directory_hashes(&t).await;
    let found = drift.check(&cx, DriftMode::Full).await.unwrap();
    assert_eq!(
        found.drift, 5,
        "company, person, address, account and the purged person"
    );
    assert_eq!(
        directory_hashes(&t).await,
        before,
        "the checker never repairs"
    );
    let (count, at, full_at): (Option<i64>, Option<String>, Option<String>) = sqlx::query_as(
        "SELECT last_drift_count, last_drift_at::text, last_drift_full_at::text \
         FROM directory.sync_state",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap();
    assert_eq!(count, Some(5));
    assert!(at.is_some() && full_at.is_some());
    let readiness = DirectoryReader::new(t.test.db().clone())
        .readiness(&cx)
        .await
        .unwrap();
    assert!(!readiness.ready);
}

#[tokio::test]
async fn drift_clean_after_backfill() {
    let (t, cx) = app().await;
    populate(&t, &cx, 8, 4, 3).await;
    // The previous binary wrote all of it: the Directory is empty and nothing is complete.
    sqlx::query(
        "TRUNCATE directory.person, directory.organization, directory.account, directory.identifier, \
         directory.identifier_assertion, directory.relation, directory.relation_assertion, \
         directory.attribute, directory.merge_record, directory.decision CASCADE",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    let before = drift.check(&cx, DriftMode::Full).await.unwrap();
    assert!(before.drift >= 15, "every row is missing: {}", before.drift);
    let reads = DirectoryReader::new(t.test.db().clone());
    assert!(!reads.readiness(&cx).await.unwrap().ready);

    backfill(&t, &cx).await;
    let after = drift.check(&cx, DriftMode::Full).await.unwrap();
    assert_eq!(after.drift, 0);
    let readiness = reads.readiness(&cx).await.unwrap();
    assert!(readiness.ready, "{readiness:?}");
    assert_eq!(readiness.last_drift_count, Some(0));
}

/// The CRM's source with a count of the rows each read returned.
struct Counting {
    inner: Arc<dyn MirrorSource>,
    people: AtomicUsize,
    organizations: AtomicUsize,
    accounts: AtomicUsize,
}

#[async_trait::async_trait]
impl MirrorSource for Counting {
    fn plugin(&self) -> &'static str {
        self.inner.plugin()
    }
    async fn people(&self, cx: &Ctx, s: MirrorSelect) -> Result<Vec<PersonMirror>, DirectoryError> {
        let rows = self.inner.people(cx, s).await?;
        self.people.fetch_add(rows.len(), Ordering::SeqCst);
        Ok(rows)
    }
    async fn organizations(
        &self,
        cx: &Ctx,
        s: MirrorSelect,
    ) -> Result<Vec<OrganizationMirror>, DirectoryError> {
        let rows = self.inner.organizations(cx, s).await?;
        self.organizations.fetch_add(rows.len(), Ordering::SeqCst);
        Ok(rows)
    }
    async fn accounts(
        &self,
        cx: &Ctx,
        after: Option<(String, String)>,
        limit: i64,
    ) -> Result<Vec<AccountUpsert>, DirectoryError> {
        let rows = self.inner.accounts(cx, after, limit).await?;
        self.accounts.fetch_add(rows.len(), Ordering::SeqCst);
        Ok(rows)
    }
}

#[tokio::test]
async fn drift_sample_run_is_bounded() {
    let (t, cx) = app().await;
    populate(&t, &cx, 30, 12, 9).await;
    backfill(&t, &cx).await;
    let counting = Arc::new(Counting {
        inner: wrapt_app::modules::crm::mirror_source(&t.app.platform),
        people: AtomicUsize::new(0),
        organizations: AtomicUsize::new(0),
        accounts: AtomicUsize::new(0),
    });
    let drift = wrapt_directory::DirectoryDrift::new(t.test.db().clone(), Some(counting.clone()));
    for _ in 0..5 {
        let report = drift.check(&cx, DriftMode::Sample(5)).await.unwrap();
        assert_eq!(report.drift, 0);
        assert!(!report.full && report.checked > 0 && report.checked <= 15);
    }
    for (name, counter) in [
        ("people", &counting.people),
        ("organizations", &counting.organizations),
        ("accounts", &counting.accounts),
    ] {
        let read = counter.load(Ordering::SeqCst);
        assert!(
            read > 0 && read <= 5 * 5,
            "{name}: {read} rows in five sample runs"
        );
    }
    // A sample run leaves the full-run mark alone.
    let full: Option<String> =
        sqlx::query_scalar("SELECT last_drift_full_at::text FROM directory.sync_state")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(full.is_none());
    let at: Option<String> =
        sqlx::query_scalar("SELECT last_drift_at::text FROM directory.sync_state")
            .fetch_one(t.test.admin())
            .await
            .unwrap();
    assert!(at.is_some());
}

async fn rule_rows(t: &TestApp) -> i64 {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM directory.domain_rule) \
         + (SELECT count(*) FROM directory.match_override)",
    )
    .fetch_one(t.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn drift_detects_rule_difference() {
    let (t, cx) = app().await;
    populate(&t, &cx, 2, 2, 0).await;
    let drift = wrapt_app::modules::directory::drift_checker(&t.app.platform);
    // Before the rules are copied nothing is compared (the seeded rules are not drift).
    assert_eq!(drift.check(&cx, DriftMode::Full).await.unwrap().drift, 0);
    backfill(&t, &cx).await;
    for mode in [DriftMode::Full, DriftMode::Sample(5)] {
        assert_eq!(drift.check(&cx, mode).await.unwrap().drift, 0, "{mode:?}");
    }
    let copied = rule_rows(&t).await;

    // The previous binary's edits skip the Directory: a new rule, a changed rule, a new override.
    for sql in [
        "INSERT INTO crm.domain_rule (pattern, kind, source) VALUES ('rolledback.example', 'ignored', 'manual')",
        "UPDATE crm.domain_rule SET kind = 'disposable' WHERE pattern = 'gmail.com'",
    ] {
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .execute(t.test.admin())
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO crm.match_override (id, subject_kind, subject_key, target_ref, created_by) \
         SELECT gen_random_uuid(), 'domain', 'old.example', 'C-1', id FROM identity.\"user\" LIMIT 1",
    )
    .execute(t.test.admin())
    .await
    .unwrap();
    let before = rule_rows(&t).await;
    let sample = drift.check(&cx, DriftMode::Sample(5)).await.unwrap();
    assert_eq!(
        sample.drift, 3,
        "two rules and one override differ, on a sample run too"
    );
    let full = drift.check(&cx, DriftMode::Full).await.unwrap();
    assert_eq!(full.drift, 3);
    assert_eq!(rule_rows(&t).await, before, "the checker never repairs");
    assert_eq!(before, copied);
    let gate = wrapt_app::modules::directory::gate(&t.app.platform);
    assert!(!gate.serves(&cx).await, "a rule difference closes the gate");

    // The roll-forward repair copies the rules again and the next full run is clean.
    backfill(&t, &cx).await;
    assert_eq!(drift.check(&cx, DriftMode::Full).await.unwrap().drift, 0);
    assert!(gate.serves(&cx).await);
    assert_eq!(
        rule_rows(&t).await,
        copied + 1 + 1,
        "the new rule and the override arrived"
    );

    // A rule the CRM deleted by the previous binary is removed by the repair.
    sqlx::query("DELETE FROM crm.domain_rule WHERE pattern = 'rolledback.example'")
        .execute(t.test.admin())
        .await
        .unwrap();
    assert_eq!(drift.check(&cx, DriftMode::Full).await.unwrap().drift, 1);
    backfill(&t, &cx).await;
    assert_eq!(drift.check(&cx, DriftMode::Full).await.unwrap().drift, 0);
}
