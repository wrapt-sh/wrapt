//! The project backfill and the adoption report of the CRM (ADR-0112, PJ6 T2): batched, resumable,
//! idempotent, only `project_id` changes, and the gate's counts follow the data.

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;
use uuid::Uuid;
use wrapt_crm::{CrmAdoption, CrmProjectBackfill};
use wrapt_projects_api::{DEFAULT_PROJECT_ID, ModuleAdoption};

use crate::support::{Fx, cmd, pii_member};

/// A hash of every row of each root without its `project_id`, and of the module's entities.
const HASHES: [&str; 9] = [
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.pipeline t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.company t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.company_domain t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.person t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.person_email t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.custom_field_def t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.web_day_asof t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM crm.signal_rule t",
    "SELECT md5(coalesce(string_agg((to_jsonb(t) - 'project_id')::text, '|' ORDER BY (to_jsonb(t) - 'project_id')::text), '')) FROM graph.entity t WHERE module = 'crm'",
];

/// Rows of the module's tables and entities that carry a project other than `project`.
const NOT_IN_DEFAULT: [&str; 9] = [
    "SELECT count(*) FROM crm.pipeline WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.company WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.company_domain WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.person WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.person_email WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.custom_field_def WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.web_day_asof WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM crm.signal_rule WHERE project_id IS DISTINCT FROM $1",
    "SELECT count(*) FROM graph.entity WHERE module = 'crm' AND project_id IS DISTINCT FROM $1",
];

async fn hashes(fx: &Fx) -> Vec<String> {
    let mut out = Vec::new();
    for sql in HASHES {
        out.push(
            sqlx::query_scalar(sql)
                .fetch_one(fx.test.admin())
                .await
                .unwrap(),
        );
    }
    out
}

async fn seed(fx: &Fx) {
    let cx = fx.cx(pii_member(1));
    for (n, name) in ["Kestrel Robotics", "Heron Labs", "Ibis Freight"]
        .into_iter()
        .enumerate()
    {
        fx.service
            .create_company(
                &cx,
                cmd(json!({
                    "name": name,
                    "domains": [format!("co{n}.example")],
                    "deal": {}
                })),
            )
            .await
            .unwrap();
        fx.service
            .create_person(
                &cx,
                cmd(json!({
                    "full_name": format!("Person {n}"),
                    "emails": [{"email": format!("p{n}@co{n}.example")}]
                })),
            )
            .await
            .unwrap();
    }
    sqlx::query(
        "INSERT INTO crm.web_day_asof (company_id, day, as_of, project_id) \
         SELECT id, '2026-11-01', now(), '01930000-0000-7000-8000-00000000de01'::uuid FROM crm.company",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, position, project_id) \
         VALUES (gen_random_uuid(), 'company', 'seg', 'Segment', 'text', 91, '01930000-0000-7000-8000-00000000de01')",
    )
    .execute(fx.test.admin())
    .await
    .unwrap();
    // Rows written now are born with their project; the backfill is for the ones written before
    // projects existed, which have none.
    for table in [
        "pipeline",
        "company",
        "company_domain",
        "person",
        "person_email",
        "custom_field_def",
        "web_day_asof",
        "signal_rule",
    ] {
        // pre-contract shape: the job still serves held tables and resumability, so the column
        // is nullable again for this test.
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "ALTER TABLE crm.{table} ALTER COLUMN project_id DROP NOT NULL"
        )))
        .execute(fx.test.admin())
        .await
        .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE crm.{table} SET project_id = NULL"
        )))
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'crm'")
        .execute(fx.test.admin())
        .await
        .unwrap();
}

fn parts(fx: &Fx) -> (CrmProjectBackfill, CrmAdoption) {
    (
        CrmProjectBackfill::new(fx.test.db().clone(), fx.graph.clone()),
        CrmAdoption::new(
            fx.test.db().clone(),
            fx.graph.clone(),
            fx.deps.clock.clone(),
        ),
    )
}

#[tokio::test]
async fn the_backfill_is_batched_resumable_idempotent_and_changes_only_the_project() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (backfill, adoption) = parts(&fx);
    let cx = fx.system_cx();

    assert_eq!(adoption.module(), "crm");
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());
    let before = hashes(&fx).await;
    let counts_before = (fx.count("company").await, fx.count("person").await);

    // Interrupted after three batches of two: not done, work remains.
    let calls = AtomicUsize::new(0);
    let first = backfill
        .backfill(&cx, 2, || calls.fetch_add(1, Ordering::SeqCst) >= 3)
        .await
        .unwrap();
    assert!(!first.done);
    assert!(first.rows > 0);
    assert!(adoption.count_unscoped().await.unwrap() > 0);
    assert!(!adoption.project_adopted().await.unwrap());

    // Resumed: finishes, and every row and entity carries the first project.
    let second = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert!(second.done);
    assert!(second.entities > 0);
    for sql in NOT_IN_DEFAULT {
        let n: i64 = sqlx::query_scalar(sql)
            .bind(DEFAULT_PROJECT_ID)
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{sql}");
    }
    assert_eq!(adoption.count_unscoped().await.unwrap(), 0);
    assert!(adoption.project_adopted().await.unwrap());

    // Idempotent: a third run writes nothing.
    let third = backfill.backfill(&cx, 2, || false).await.unwrap();
    assert_eq!((third.rows, third.entities, third.done), (0, 0, true));

    // Nothing but the project changed: counts and row hashes equal.
    assert_eq!(hashes(&fx).await, before);
    assert_eq!(
        (fx.count("company").await, fx.count("person").await),
        counts_before
    );
}

#[tokio::test]
async fn a_null_introduced_later_is_counted_and_the_report_turns_back() {
    let fx = Fx::new().await;
    seed(&fx).await;
    let (backfill, adoption) = parts(&fx);
    backfill
        .backfill(&fx.system_cx(), 0, || false)
        .await
        .unwrap();
    assert!(adoption.project_adopted().await.unwrap());

    sqlx::query("UPDATE crm.signal_rule SET project_id = NULL WHERE key = 'ab_exposure'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
    assert!(!adoption.project_adopted().await.unwrap());

    // An entity without a project counts too.
    backfill
        .backfill(&fx.system_cx(), 0, || false)
        .await
        .unwrap();
    let entity: Uuid =
        sqlx::query_scalar("SELECT id FROM graph.entity WHERE module = 'crm' LIMIT 1")
            .fetch_one(fx.test.admin())
            .await
            .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE id = $1")
        .bind(entity)
        .execute(fx.test.admin())
        .await
        .unwrap();
    assert_eq!(adoption.count_unscoped().await.unwrap(), 1);
}

/// The people and companies the Directory owns since release R2 (DR5b) are still the CRM's to
/// count (`count_entities` reads the CRM tables), so the back-fill must fill their graph rows too,
/// or the adoption report would never turn true.
#[tokio::test]
async fn the_backfill_fills_people_and_companies_owned_by_the_directory() {
    let fx = Fx::new().await;
    seed(&fx).await;
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'directory'")
        .execute(fx.test.admin())
        .await
        .unwrap();
    let without: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE module = 'directory' AND project_id IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert!(without > 0, "the world has people and companies");
    let (backfill, adoption) = parts(&fx);
    assert!(!adoption.project_adopted().await.unwrap());
    let done = backfill
        .backfill(&fx.system_cx(), 0, || false)
        .await
        .unwrap();
    assert!(done.done);
    let left: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM graph.entity WHERE module IN ('crm', 'directory') AND project_id IS NULL",
    )
    .fetch_one(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(left, 0);
    assert!(adoption.project_adopted().await.unwrap());
}
