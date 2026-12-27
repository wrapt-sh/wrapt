//! `project_id` on the CRM roots (ADR-0112, PJ6 T1, contracted by PJ8a): NOT NULL, indexed, a
//! validated foreign key, the per-project unique indexes replacing the old global ones, and the
//! frozen statements of the previous binary (N-1) refused loudly (the known limit of a contract
//! step, ADR-0003). Needs `WRAPT_TEST_DATABASE_URL`.

use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_testkit::TestDb;

const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";

/// The roots that carry the column.
const ROOTS: [&str; 8] = [
    "pipeline",
    "company",
    "company_domain",
    "person",
    "person_email",
    "custom_field_def",
    "web_day_asof",
    "signal_rule",
];

// The previous binary's inserts, frozen: do not edit them to fit a later schema.
// CP3b: N-1 is CP3a, whose pipeline insert (`provision`) no longer names `currency`.
const FROZEN_N1_PIPELINE: &str = "INSERT INTO crm.pipeline (id, slug, name, value_mode) \
     VALUES ($1, 'n1-pipeline', 'Old pipeline', 'manual')";
const FROZEN_N1_COMPANY: &str = "INSERT INTO crm.company (id, number, name, origin, created_by, \
     updated_by, created_via, updated_via) \
     VALUES ($1, 9001, 'Old Co', 'manual', $2::uuid, $2::uuid, '{}', '{}')";
const FROZEN_N1_PERSON: &str = "INSERT INTO crm.person (id, number, full_name, origin, created_by, \
     updated_by, created_via, updated_via) \
     VALUES ($1, 9001, 'Old Person', 'manual', $2::uuid, $2::uuid, '{}', '{}')";
const FROZEN_N1_FIELD: &str = "INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, position) \
     VALUES ($1, 'company', 'n1_field', 'Old field', 'text', 90)";

#[tokio::test]
async fn every_root_has_a_not_null_indexed_column_with_a_validated_foreign_key() {
    let t = TestDb::new().await.unwrap();
    for table in ROOTS {
        let nullable: String = query_scalar(
            "SELECT is_nullable FROM information_schema.columns WHERE table_schema = 'crm' \
             AND table_name = $1 AND column_name = 'project_id'",
        )
        .bind(table)
        .fetch_one(t.admin())
        .await
        .unwrap_or_else(|e| panic!("{table}: {e}"));
        assert_eq!(nullable, "NO", "{table}");
        let indexed: i64 = query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'crm' AND tablename = $1 \
             AND indexdef LIKE '%(project_id)%'",
        )
        .bind(table)
        .fetch_one(t.admin())
        .await
        .unwrap();
        assert_eq!(indexed, 1, "{table}");
        let validated: Vec<bool> = query_scalar(
            "SELECT c.convalidated FROM pg_constraint c JOIN pg_attribute a \
             ON a.attrelid = c.conrelid AND a.attnum = ANY (c.conkey) \
             WHERE c.conrelid = ('crm.' || $1)::regclass AND c.contype = 'f' \
             AND a.attname = 'project_id' AND c.confrelid = 'projects.project'::regclass",
        )
        .bind(table)
        .fetch_all(t.admin())
        .await
        .unwrap();
        assert_eq!(validated, [true], "{table}: one validated foreign key");
    }
}

#[tokio::test]
async fn the_per_project_unique_indexes_replace_the_old_ones() {
    let t = TestDb::new().await.unwrap();
    for (table, columns) in [
        ("pipeline", "(project_id, slug)"),
        ("company_domain", "(project_id, domain)"),
        ("person_email", "(project_id, email)"),
        ("custom_field_def", "(project_id, entity_type, key)"),
    ] {
        let n: i64 = query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'crm' AND tablename = $1 \
             AND indexdef LIKE 'CREATE UNIQUE INDEX%' AND indexdef LIKE '%' || $2 || '%'",
        )
        .bind(table)
        .bind(columns)
        .fetch_one(t.admin())
        .await
        .unwrap();
        assert_eq!(n, 1, "{table} {columns}");
    }
    // The old global unique indexes are gone (PJ8a contract step).
    for (table, old) in [
        ("pipeline", "(slug)"),
        ("company_domain", "(domain)"),
        ("person_email", "(email)"),
        ("custom_field_def", "(entity_type, key)"),
    ] {
        let n: i64 = query_scalar(
            "SELECT count(*) FROM pg_indexes WHERE schemaname = 'crm' AND tablename = $1 \
             AND indexdef LIKE 'CREATE UNIQUE INDEX%' AND indexdef LIKE '%' || $2 || '%'",
        )
        .bind(table)
        .bind(old)
        .fetch_one(t.admin())
        .await
        .unwrap();
        assert_eq!(n, 0, "{table} {old}");
    }
}

#[tokio::test]
async fn frozen_n1_inserts_are_refused_because_the_project_is_required() {
    let t = TestDb::new().await.unwrap();
    let (pipeline, company, person, field) = (
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
        Uuid::now_v7(),
    );
    // A previous-release insert names no project; after the contract it fails loudly with a
    // not-null violation (23502) rather than writing a row with no project.
    for (name, sql, id, with_user) in [
        ("pipeline", FROZEN_N1_PIPELINE, pipeline, false),
        ("company", FROZEN_N1_COMPANY, company, true),
        ("person", FROZEN_N1_PERSON, person, true),
        ("custom_field_def", FROZEN_N1_FIELD, field, false),
    ] {
        let q = sqlx::query(sql).bind(id);
        let q = if with_user { q.bind(SYSTEM) } else { q };
        let error = q.execute(t.admin()).await.unwrap_err();
        let code = error
            .as_database_error()
            .and_then(|e| e.code().map(|c| c.to_string()));
        assert_eq!(code.as_deref(), Some("23502"), "{name}");
    }
    // No row was written, and no signal rule is left without a project.
    let rules: i64 = query_scalar("SELECT count(*) FROM crm.signal_rule WHERE project_id IS NULL")
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(rules, 0);
    let rows: i64 = query_scalar("SELECT count(*) FROM crm.company WHERE number = 9001")
        .fetch_one(t.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0);
}
