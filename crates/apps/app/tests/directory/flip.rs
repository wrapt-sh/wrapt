//! The flip of release R2 (DR5b, ADR-0126 section 15): the migrations that hand the `P` and `C`
//! prefixes to the Directory, run against a database put back in release R1's shape
//! (`r2_shape::unflip`). Needs `WRAPT_TEST_DATABASE_URL`.
//!
//! * `flip_keeps_ids_numbers_aliases`: the graph migration changes the owner of the `P`/`C`
//!   prefixes and rows and nothing else (ids, numbers, aliases, states, titles, links);
//! * `r2_shape_matches_r1_simulation`: the shape the real R2 migrations leave equals the frozen
//!   `fixtures/r2_shape.sql` part 1 that DR5a's tests simulated, and R2 revokes no privilege.
//!   Part 2 of the fixture (the records R2 writes at run time) is compared by the groups that
//!   write them.

use std::path::Path;

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::{DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_crm_api::{CreateCompany, CreatePerson, MergeCompany, MergePerson};
use wrapt_testkit::TestDb;

use crate::support::{self, MAYA, r2_shape};

/// The migrations that change shape, in the order the migrator applies them (the Directory's
/// sequence grant needs the graph's sequences, the CRM's widening and grants are independent).
const FLIP_MIGRATIONS: [&str; 5] = [
    "crates/platform/graph/migrations/20261208100000_people_organizations_owned_by_directory.sql",
    "crates/modules/directory/impl/migrations/20261208100100_directory_key_sequences.sql",
    "crates/modules/crm/impl/migrations/20261208100200_origin_directory.sql",
    "crates/modules/crm/impl/migrations/20261208100210_origin_directory_validate.sql",
    "crates/modules/crm/impl/migrations/20261208100300_directory_reverse_write_grants.sql",
];

/// The text of a migration file. Read at run time so a test of a missing migration fails with its
/// name instead of failing to compile.
pub fn migration(relative: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    std::fs::read_to_string(root.join(relative))
        .unwrap_or_else(|e| panic!("the R2 migration {relative} does not exist: {e}"))
}

async fn apply(test: &TestDb, relative: &str) {
    sqlx::raw_sql(sqlx::AssertSqlSafe(migration(relative)))
        .execute(test.admin())
        .await
        .unwrap_or_else(|e| panic!("{relative}: {e}"));
}

fn body<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
    serde_json::from_value(v).unwrap()
}

/// Every graph row of the registry as JSON with `module` left out, sorted: what the flip must not
/// change.
async fn graph_without_module(test: &TestDb) -> Vec<String> {
    let mut lines = Vec::new();
    for (table, order) in [
        ("graph.entity", "id"),
        ("graph.alias", "alias"),
        ("graph.link", "id"),
    ] {
        let sql =
            format!("SELECT (to_jsonb(t) - 'module')::text FROM {table} t ORDER BY {order}::text");
        let rows: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .fetch_all(test.admin())
            .await
            .unwrap();
        lines.extend(rows.into_iter().map(|r| format!("{table} {r}")));
    }
    lines
}

#[tokio::test]
async fn flip_keeps_ids_numbers_aliases() {
    let t = support::app_with(Vec::new()).await;
    let p = &t.app.platform;
    let system = Ctx::system("flip.tests", t.clock.clone());
    let clock: std::sync::Arc<dyn Clock> = t.clock.clone();
    let principal = Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
        .with_auth_time(clock.now())
        .with_data_classes(DataClassSet::ALL);
    let admin = Ctx::builder(Actor::User { user_id: MAYA }, principal, clock)
        .build()
        .unwrap();
    support::sync_jobs(&t).await;
    // The start-up the server runs: it syncs the graph registry (the `P`/`C` rows).
    t.app.startup_checks(None).await.unwrap();
    support::load_fixture_people(&t).await;
    let crm = wrapt_app::modules::crm::service(p);

    // People and companies, one of each merged into another (a graph alias for the merged key).
    let mut companies = Vec::new();
    for (name, domain) in [
        ("Flip Co One", "flip-one.example"),
        ("Flip Co Two", "flip-two.example"),
        ("Flip Co Three", "flip-three.example"),
    ] {
        let c: CreateCompany = body(json!({"name": name, "domains": [domain]}));
        companies.push(crm.create_company(&system, c).await.unwrap().key);
    }
    let mut people = Vec::new();
    for (name, email) in [
        ("Flip Person One", "one@flip-one.example"),
        ("Flip Person Two", "two@flip-one.example"),
        ("Flip Person Three", "three@flip-two.example"),
    ] {
        let person: CreatePerson =
            body(json!({"full_name": name, "emails": [{"email": email, "primary": true}]}));
        people.push(crm.create_person(&system, person).await.unwrap().key);
    }
    crm.merge_company(
        &admin,
        &companies[1],
        body::<MergeCompany>(json!({"into": companies[0]})),
        None,
    )
    .await
    .unwrap();
    crm.merge_person(
        &admin,
        &people[1],
        body::<MergePerson>(json!({"into": people[0]})),
        None,
    )
    .await
    .unwrap();
    let aliases: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.alias")
        .fetch_one(t.test.admin())
        .await
        .unwrap();
    assert!(aliases >= 2, "the merges left aliases ({aliases})");

    // The database as release R1 leaves it, then the real R2 graph migration.
    r2_shape::unflip(&t.test).await;
    let owners: Vec<(String, String)> = sqlx::query_as(
        "SELECT prefix, module FROM graph.prefix WHERE prefix IN ('C', 'P') ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        owners,
        [("C".into(), "crm".into()), ("P".into(), "crm".into())],
        "the simulated R1 database"
    );
    let before = graph_without_module(&t.test).await;
    let modules_before: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, module FROM graph.entity ORDER BY id")
            .fetch_all(t.test.admin())
            .await
            .unwrap();

    apply(&t.test, FLIP_MIGRATIONS[0]).await;
    // Idempotent: a second run changes nothing.
    apply(&t.test, FLIP_MIGRATIONS[0]).await;

    assert_eq!(
        graph_without_module(&t.test).await,
        before,
        "ids, numbers, aliases, states, titles and links are untouched"
    );
    let owners: Vec<(String, String)> = sqlx::query_as(
        "SELECT prefix, module FROM graph.prefix WHERE prefix IN ('C', 'P') ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        owners,
        [
            ("C".into(), "directory".into()),
            ("P".into(), "directory".into())
        ]
    );
    let rows: Vec<(Uuid, Option<String>, String)> =
        sqlx::query_as("SELECT id, prefix, module FROM graph.entity ORDER BY id")
            .fetch_all(t.test.admin())
            .await
            .unwrap();
    assert_eq!(rows.len(), modules_before.len());
    for ((id, prefix, module), (id0, module0)) in rows.iter().zip(&modules_before) {
        assert_eq!(id, id0);
        match prefix.as_deref() {
            Some("P" | "C") => assert_eq!(module, "directory", "{id}"),
            _ => assert_eq!(module, module0, "{id}: only people and organizations move"),
        }
    }
    assert!(
        rows.iter()
            .any(|(_, p, m)| p.as_deref() == Some("P") && m == "directory"),
        "the world has people"
    );
    // The keys of the world still resolve to the same ids.
    for key in companies.iter().chain(&people) {
        let (prefix, number) = key.split_once('-').unwrap();
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM graph.entity WHERE prefix = $1 AND number = $2",
        )
        .bind(prefix)
        .bind(number.parse::<i64>().unwrap())
        .fetch_one(t.test.admin())
        .await
        .unwrap();
        assert_eq!(n, 1, "{key}");
    }
}

/// Seeds the same fictional people, companies and an alias into a database by plain SQL, so two
/// databases can be compared. Every row is owned by `crm` (release R1).
async fn seed(test: &TestDb) {
    // The registry rows a database holds once a server has started (release R1 syncs them).
    for (prefix, entity_type) in [("P", "person"), ("C", "company")] {
        sqlx::query(
            "INSERT INTO graph.prefix (prefix, module, entity_type, autodetect, children) \
             VALUES ($1, 'crm', $2, false, '{}') ON CONFLICT (prefix) DO NOTHING",
        )
        .bind(prefix)
        .bind(entity_type)
        .execute(test.admin())
        .await
        .unwrap();
    }
    for (i, (prefix, kind)) in [("P", "person"), ("C", "company"), ("P", "person")]
        .into_iter()
        .enumerate()
    {
        let id = Uuid::from_u128(0x0193_b000_0000_7000_8000_0000_0000_0001 + i as u128);
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, \
             visibility) VALUES ($1, $2, $3, 'crm', $4, $5, 'active', 'org')",
        )
        .bind(id)
        .bind(prefix)
        .bind(i64::try_from(i).unwrap() + 1)
        .bind(kind)
        .bind(format!("Seed {i}"))
        .execute(test.admin())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO graph.alias (alias, entity_id, reason) VALUES ('P-900', $1, 'merged')",
    )
    .bind(Uuid::from_u128(0x0193_b000_0000_7000_8000_0000_0000_0001))
    .execute(test.admin())
    .await
    .unwrap();
}

/// The shape of the flip: owners of the registry and rows, and the CRM's `origin` checks.
async fn shape(test: &TestDb) -> Vec<String> {
    let mut lines = Vec::new();
    for sql in [
        "SELECT 'prefix ' || to_jsonb(p)::text FROM graph.prefix p ORDER BY prefix",
        "SELECT 'entity ' || jsonb_build_object('id', id, 'prefix', prefix, 'number', number, \
         'module', module)::text FROM graph.entity ORDER BY id",
        "SELECT 'alias ' || (to_jsonb(a) - 'created_at')::text FROM graph.alias a ORDER BY alias",
        "SELECT 'check ' || conrelid::regclass::text || ' ' || conname || ' ' \
         || pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid IN ('crm.person'::regclass, 'crm.company'::regclass) AND contype = 'c' \
         ORDER BY 1",
    ] {
        let rows: Vec<String> = sqlx::query_scalar(sql)
            .fetch_all(test.admin())
            .await
            .unwrap();
        lines.extend(rows);
    }
    lines
}

#[tokio::test]
async fn r2_shape_matches_r1_simulation() {
    // (a) The real R2 migrations on a database in R1's shape.
    let real = TestDb::new().await.unwrap();
    r2_shape::unflip(&real).await;
    seed(&real).await;
    let r1_privileges = r2_shape::privileges(&real).await;
    let r1_shape = shape(&real).await;
    for relative in FLIP_MIGRATIONS {
        apply(&real, relative).await;
    }
    // (b) DR5a's frozen simulation of the same flip, part 1 of the fixture.
    let simulated = TestDb::new().await.unwrap();
    r2_shape::unflip(&simulated).await;
    seed(&simulated).await;
    r2_shape::flip(&simulated).await;

    let real_shape = shape(&real).await;
    assert_ne!(real_shape, r1_shape, "the migrations changed the shape");
    let simulated_shape = shape(&simulated).await;
    let only_real: Vec<&String> = real_shape
        .iter()
        .filter(|l| !simulated_shape.contains(l))
        .collect();
    let only_simulated: Vec<&String> = simulated_shape
        .iter()
        .filter(|l| !real_shape.contains(l))
        .collect();
    assert!(
        only_real.is_empty() && only_simulated.is_empty(),
        "the real R2 migrations must leave the shape of `fixtures/r2_shape.sql` part 1; \
         only in the real shape: {only_real:#?}; only in the simulation: {only_simulated:#?}"
    );

    // R2 only adds privileges and sequence usage (the rollback floor, ADR-0126 section 15).
    let r2_privileges = r2_shape::privileges(&real).await;
    let revoked: Vec<&String> = r1_privileges
        .iter()
        .filter(|p| !r2_privileges.contains(p))
        .collect();
    assert!(revoked.is_empty(), "R2 revoked privileges: {revoked:?}");
    let added: Vec<&String> = r2_privileges
        .iter()
        .filter(|p| !r1_privileges.contains(p))
        .collect();
    assert!(
        added
            .iter()
            .any(|p| p.starts_with("graph.key_seq_p harness_directory")),
        "the Directory may use the person key sequence: {added:?}"
    );

    // Idempotent: applying the migrations to the migrated shape changes nothing.
    for relative in FLIP_MIGRATIONS {
        apply(&real, relative).await;
    }
    assert_eq!(shape(&real).await, real_shape);
}
