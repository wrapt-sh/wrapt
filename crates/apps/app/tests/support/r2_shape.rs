//! Applies `fixtures/r2_shape.sql`, the frozen shape release R2 leaves behind (ADR-0126
//! section 15), to a migrated test database: the flip alone, or the flip and the records R2
//! wrote. Runs as the test admin (a superuser).
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use wrapt_testkit::TestDb;

const SQL: &str = include_str!("../fixtures/r2_shape.sql");
const MARKER: &str = "\n-- @@ r2-records\n";

/// The fixed ids of the records the second part writes.
pub const ADOPTED_PERSON: uuid::Uuid =
    uuid::Uuid::from_u128(0x0193_a000_0000_7000_8000_0000_0000_00a1);
pub const ADOPTED_COMPANY: uuid::Uuid =
    uuid::Uuid::from_u128(0x0193_a000_0000_7000_8000_0000_0000_00a2);
pub const UNADOPTED_PERSON: uuid::Uuid =
    uuid::Uuid::from_u128(0x0193_a000_0000_7000_8000_0000_0000_00b1);
pub const UNADOPTED_COMPANY: uuid::Uuid =
    uuid::Uuid::from_u128(0x0193_a000_0000_7000_8000_0000_0000_00b2);

/// The database as release R1 leaves it, derived from a database the real R2 migrations have
/// migrated (DR5b): `P`/`C` owned by `crm` in `graph.prefix` and `graph.entity`, the CRM's
/// `origin` checks as R1 created them, and the privileges R2 adds taken away again (the
/// Directory's usage of the `P`/`C` key sequences and its reverse-write privileges on the CRM's
/// tables). It is the "before" of the flip simulations. No row may carry the origin `directory`.
const UNFLIP: &str = r#"
UPDATE graph.prefix SET module = 'crm' WHERE prefix IN ('P', 'C');
UPDATE graph.entity SET module = 'crm' WHERE prefix IN ('P', 'C');
DO $$
DECLARE
    c record;
BEGIN
    FOR c IN
        SELECT conrelid::regclass AS rel, conname FROM pg_constraint
        WHERE conrelid IN ('crm.person'::regclass, 'crm.company'::regclass)
          AND contype = 'c' AND pg_get_constraintdef(oid) LIKE '%origin%'
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I', c.rel, c.conname);
    END LOOP;
    ALTER TABLE crm.person ADD CONSTRAINT person_origin_check CHECK (origin IN
        ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form'));
    ALTER TABLE crm.company ADD CONSTRAINT company_origin_check CHECK (origin IN
        ('manual', 'meeting', 'loop', 'import', 'product', 'stripe', 'web_form'));
END $$;
REVOKE ALL ON SEQUENCE graph.key_seq_p, graph.key_seq_c FROM harness_directory;
REVOKE ALL ON crm.person, crm.person_email, crm.company, crm.company_domain, crm.affiliation,
    crm.company_account FROM harness_directory;
"#;

/// Puts a migrated database back into the shape release R1 leaves (see [`UNFLIP`]).
pub async fn unflip(test: &TestDb) {
    sqlx::raw_sql(UNFLIP).execute(test.admin()).await.unwrap();
}

/// Every privilege on a table or sequence of the `graph`, `crm` and `directory` schemas, as
/// `schema.object grantee privilege` lines, sorted. Used to prove that R2 only adds privileges.
pub async fn privileges(test: &TestDb) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT n.nspname || '.' || c.relname || ' ' || a.grantee::regrole::text || ' ' \
                || a.privilege_type AS line \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace, \
              LATERAL aclexplode(c.relacl) a \
         WHERE c.relkind IN ('r', 'p', 'S', 'v') AND n.nspname IN ('graph', 'crm', 'directory') \
         ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap()
}

fn parts() -> (&'static str, &'static str) {
    SQL.split_once(MARKER)
        .expect("the fixture has its marker line")
}

/// Only the flip: `P` and `C` owned by `directory`, the CRM's origin checks widened.
pub async fn flip(test: &TestDb) {
    let (flip, _) = parts();
    sqlx::raw_sql(flip).execute(test.admin()).await.unwrap();
}

/// The flip and the records R2 wrote. Apply it once per database.
pub async fn full(test: &TestDb) {
    flip(test).await;
    let (_, records) = parts();
    sqlx::raw_sql(records).execute(test.admin()).await.unwrap();
}

/// The `P-n` / `C-n` key of a record of the second part.
pub async fn key_of(test: &TestDb, id: uuid::Uuid) -> String {
    let (prefix, number): (String, i64) =
        sqlx::query_as("SELECT prefix, number FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(test.admin())
            .await
            .unwrap();
    format!("{prefix}-{number}")
}
