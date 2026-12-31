//! PJ8a and PJ8b, the projects contract waves (ADR-0112, plans `2026-11-15-pj8a-projects-contract`
//! and `2026-11-16-pj8b-projects-contract`): the
//! migrations that finish the tail of the `project_id` backfill, make the column `NOT NULL`,
//! validate the foreign keys and swap the global uniques for the per-project ones.
//!
//! The tests build an "upgraded owner database" (every migration older than the contract wave
//! applied, rows with and without a project in every table of the scope, the old uniques in
//! place) and run the whole plan over it. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{Connection, PgConnection, query, query_scalar, raw_sql};
use wrapt_db::migrate::{MigrateError, MigrationOrder, MigrationPlan, MigratorSpec, run_all};
use wrapt_testkit::{TestDb, workspace_plan};

/// The first project, inserted by the projects migrator.
const DEFAULT: &str = "01930000-0000-7000-8000-00000000de01";
/// The second project the uniqueness test creates.
const SECOND: &str = "01930000-0000-7000-8000-00000000de02";
/// The first migration version of the contract waves (PJ8a; PJ8b files are newer still).
const WAVE: i64 = 20_261_115_000_000;

/// Every table and column the wave makes `NOT NULL`.
const SCOPE: &[(&str, &str)] = &[
    ("tasks.task", "platform_project_id"),
    ("tasks.label", "project_id"),
    ("tasks.task_type", "project_id"),
    ("tasks.custom_field_def", "project_id"),
    ("notes.space", "project_id"),
    ("notes.note", "project_id"),
    ("meetings.meeting", "project_id"),
    ("crm.pipeline", "project_id"),
    ("crm.company", "project_id"),
    ("crm.company_domain", "project_id"),
    ("crm.person", "project_id"),
    ("crm.person_email", "project_id"),
    ("crm.custom_field_def", "project_id"),
    ("crm.web_day_asof", "project_id"),
    ("crm.signal_rule", "project_id"),
    ("campaigns.campaign", "project_id"),
    ("outreach.draft", "project_id"),
    ("outreach.send_request", "project_id"),
    ("product.dashboard", "project_id"),
    ("product.saved_insight", "project_id"),
    ("boards.board", "project_id"),
    ("boards.folder", "project_id"),
    ("loops.loop", "project_id"),
    ("loops.run", "project_id"),
    ("threads.thread", "platform_project_id"),
    // PJ8b: the tables PJ8a held because the previous binary could still write a null project.
    ("analytics.property", "project_id"),
    ("analytics.annotation", "project_id"),
    ("experiments.experiment", "project_id"),
    ("experiments.flag", "project_id"),
    ("experiments.layer", "project_id"),
    ("revenue.source", "project_id"),
    ("meetings.series", "project_id"),
];

/// Foreign keys that the wave validates (schema.table, constraint).
const FKS: &[(&str, &str)] = &[
    ("tasks.task", "task_platform_project_fk"),
    ("tasks.label", "label_project_fk"),
    ("tasks.task_type", "task_type_project_fk"),
    ("tasks.custom_field_def", "custom_field_def_project_fk"),
    ("tasks.type_field", "type_field_type_project_fk"),
    ("tasks.task", "task_type_key_project_fk"),
    ("notes.space", "space_project_fk"),
    ("notes.note", "note_project_fk"),
    ("meetings.meeting", "meeting_project_fk"),
    ("crm.pipeline", "pipeline_project_fk"),
    ("crm.company", "company_project_fk"),
    ("crm.company_domain", "company_domain_project_fk"),
    ("crm.person", "person_project_fk"),
    ("crm.person_email", "person_email_project_fk"),
    ("crm.custom_field_def", "custom_field_def_project_fk"),
    ("crm.web_day_asof", "web_day_asof_project_fk"),
    ("crm.signal_rule", "signal_rule_project_fk"),
    ("campaigns.campaign", "campaign_project_fk"),
    ("outreach.draft", "draft_project_fk"),
    ("outreach.send_request", "send_request_project_fk"),
    ("product.dashboard", "dashboard_project_fk"),
    ("product.saved_insight", "saved_insight_project_fk"),
    ("analytics.property", "property_project_fk"),
    ("analytics.annotation", "annotation_project_fk"),
    ("experiments.experiment", "experiment_project_fk"),
    ("experiments.flag", "flag_project_fk"),
    ("experiments.layer", "layer_project_fk"),
    ("revenue.source", "source_project_fk"),
    ("meetings.series", "series_project_fk"),
];

/// The old global uniques (indexes and constraint-backed indexes) that must be gone.
const DROPPED: &[(&str, &str)] = &[
    ("tasks", "label_name"),
    ("tasks", "task_live_status_rank"),
    ("notes", "space_private_owner"),
    ("campaigns", "campaign_slug"),
    ("product", "dashboard_slug_key"),
    ("crm", "pipeline_slug_key"),
    ("crm", "company_domain_pkey"),
    ("crm", "person_email_pkey"),
    ("crm", "custom_field_def_entity_type_key_key"),
    ("tasks", "custom_field_def_entity_type_key_key"),
    ("meetings", "series_ical_uid_key"),
    // PJ8c (types seed): the global keys of task types and their mappings.
    ("tasks", "task_type_pkey"),
    ("tasks", "type_field_pkey"),
    ("boards", "folder_name_lower"),
    ("analytics", "property_slug_key"),
    ("experiments", "flag_key_live"),
    ("experiments", "layer_key_key"),
];

/// The per-project replacements that must remain (or, for the folders, be created).
const KEPT: &[(&str, &str)] = &[
    ("tasks", "label_project_name"),
    ("tasks", "task_project_status_rank"),
    ("notes", "space_private_project"),
    ("campaigns", "campaign_project_slug_key"),
    ("product", "dashboard_project_slug"),
    ("crm", "pipeline_project_slug_key"),
    ("crm", "company_domain_project_domain_key"),
    ("crm", "person_email_project_email_key"),
    ("crm", "custom_field_def_project_key"),
    ("boards", "folder_project_name"),
    ("analytics", "property_project_slug"),
    ("experiments", "flag_project_key"),
    ("experiments", "layer_project_key"),
    ("revenue", "source_project_key"),
    // PJ8c (expand) and (drop): the per-project uniques; the global ones of series and custom fields are dropped above.
    ("tasks", "task_type_project_key"),
    ("tasks", "custom_field_def_project_key"),
    ("meetings", "series_project_ical_uid_key"),
    ("tasks", "type_field_project_key"),
];

/// Whether a migration belongs to the contract wave: new (version at or after the wave), and one
/// of the files this lane adds (`*contract*` or a `*_project_fk_validate`). Later migrations of
/// other lanes are not part of it, and loops and threads already carry newer versions.
fn is_wave(version: i64, description: &str) -> bool {
    version >= WAVE
        && (description.contains("contract")
            || description.ends_with(" project fk validate")
            || is_pj8e(version, description))
}

/// The first version of PJ8e (drop of the old task and thread project columns, the PJ3 triggers).
const PJ8E: i64 = 20_261_118_000_000;

/// A PJ8e migration: `task drop ...` and `thread drop ...` at or after [`PJ8E`].
fn is_pj8e(version: i64, description: &str) -> bool {
    version >= PJ8E
        && (description.starts_with("task drop") || description.starts_with("thread drop"))
}

/// The workspace plan without the contract wave: the database as the previous release left it.
async fn pre_contract_plan() -> MigrationPlan {
    let full = workspace_plan().await.unwrap();
    let order = MigrationOrder::declared().unwrap();
    let specs = full.specs().iter().map(|spec| {
        let kept: Vec<(i64, String)> = spec
            .migrator()
            .iter()
            .filter(|m| !is_wave(m.version, &m.description))
            .map(|m| (m.version, m.sql.as_str().to_owned()))
            .collect();
        let refs: Vec<(i64, &str)> = kept.iter().map(|(v, s)| (*v, s.as_str())).collect();
        MigratorSpec::from_migrations(spec.schema().clone(), spec.crate_name(), &refs)
    });
    MigrationPlan::new(&order, specs).unwrap()
}

/// How many wave migrations the full plan holds (a guard against a test that checks nothing).
async fn wave_files() -> usize {
    let full = workspace_plan().await.unwrap();
    full.specs()
        .iter()
        .flat_map(|s| s.migrator().iter())
        .filter(|m| is_wave(m.version, &m.description))
        .count()
}

/// One row to insert into a table of the scope.
struct Row {
    table: &'static str,
    column: &'static str,
    /// The primary key column and the SQL literal of the row's key, to null it afterwards.
    pk: &'static str,
    key: String,
    insert: String,
}

/// A uuid literal that is unique per table tag `t` and row number `k`.
fn uid(t: u32, k: u32) -> String {
    format!("0193aaaa-{t:04x}-7000-8000-{k:012x}")
}

const U1: &str = "0193bbbb-0000-7000-8000-000000000001";
const U2: &str = "0193bbbb-0000-7000-8000-000000000002";
const VIA: &str = "'{\"kind\":\"test\"}'::jsonb";

/// The users every row refers to.
const USERS: &str = "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) VALUES \
    ('0193bbbb-0000-7000-8000-000000000001', 'ana@seed.example', '@ana', 'Ana', 'member', 'active', now(), now()), \
    ('0193bbbb-0000-7000-8000-000000000002', 'ben@seed.example', '@ben', 'Ben', 'member', 'active', now(), now())";

/// Rows for every table of the scope. `project` is a SQL expression (`NULL` or a quoted uuid), `k`
/// makes ids and numbers unique, `key` fills the columns that the old and the new uniques cover
/// (label name, domain, slug, folder name). `owner` is the user of a private notes space.
#[allow(clippy::too_many_lines)]
fn rows(project: &str, k: u32, key: &str, owner: &str) -> Vec<Row> {
    let p = project;
    let n = 900_000 + k; // numbers are unique per table
    let ts = "now()";
    let mut v = Vec::new();
    let mut add = |table: &'static str,
                   column: &'static str,
                   pk: &'static str,
                   key: String,
                   insert: String| {
        v.push(Row {
            table,
            column,
            pk,
            key,
            insert,
        });
    };
    let q = |s: String| format!("'{s}'");

    let t = uid(1, k);
    add(
        "tasks.task_type",
        "project_id",
        "key",
        format!("'seed_{key}_{k}'"),
        format!(
            "INSERT INTO tasks.task_type (key, label, color, icon, position, project_id) VALUES ('seed_{key}_{k}', 'Seed', '#112233', 'bug', {n}, {p})"
        ),
    );
    add(
        "tasks.task",
        "platform_project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO tasks.task (id, number, created_by, updated_by, created_via, updated_via, type_key, title, rank, origin_channel, platform_project_id) VALUES ('{t}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'seed_{key}_{k}', 'Seed task {key}', 'r{n}', 'api', {p})"
        ),
    );
    let t = uid(2, k);
    add(
        "tasks.label",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO tasks.label (id, name, color, created_by, project_id) VALUES ('{t}', '{key}', '#445566', '{U1}', {p})"
        ),
    );
    let t = uid(3, k);
    add(
        "tasks.custom_field_def",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO tasks.custom_field_def (id, entity_type, key, label, type, position, project_id) VALUES ('{t}', 'task', 'f_{key}_{k}', 'Field', 'text', {n}, {p})"
        ),
    );
    let space = uid(4, k);
    add(
        "notes.space",
        "project_id",
        "id",
        q(space.clone()),
        format!(
            "INSERT INTO notes.space (id, name, kind, owner_id, rank, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) VALUES ('{space}', 'Private {key}', 'private', '{owner}', 'r{n}', {ts}, '{owner}', {VIA}, {ts}, '{owner}', {VIA}, {p})"
        ),
    );
    let t = uid(5, k);
    add(
        "notes.note",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) VALUES ('{t}', {n}, '{space}', 'r{n}', 'Seed note {key}', '{U1}', {ts}, '{U1}', {VIA}, {ts}, '{U1}', {VIA}, {p})"
        ),
    );
    let t = uid(6, k);
    add(
        "meetings.meeting",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO meetings.meeting (id, number, created_by, updated_by, created_via, updated_via, title, created_from, project_id) VALUES ('{t}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'Seed meeting {key}', 'calendar', {p})"
        ),
    );
    let t = uid(7, k);
    add(
        "crm.pipeline",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO crm.pipeline (id, slug, name, value_mode, project_id) VALUES ('{t}', '{key}', 'Seed pipeline {key}', 'manual', {p})"
        ),
    );
    let company = uid(8, k);
    add(
        "crm.company",
        "project_id",
        "id",
        q(company.clone()),
        format!(
            "INSERT INTO crm.company (id, number, created_by, updated_by, created_via, updated_via, name, origin, project_id) VALUES ('{company}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'Seed Co {key}', 'manual', {p})"
        ),
    );
    add(
        "crm.company_domain",
        "project_id",
        "domain",
        format!("'{key}.seed.example'"),
        format!(
            "INSERT INTO crm.company_domain (domain, company_id, source, project_id) VALUES ('{key}.seed.example', '{company}', 'manual', {p})"
        ),
    );
    let person = uid(9, k);
    add(
        "crm.person",
        "project_id",
        "id",
        q(person.clone()),
        format!(
            "INSERT INTO crm.person (id, number, created_by, updated_by, created_via, updated_via, origin, project_id) VALUES ('{person}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'manual', {p})"
        ),
    );
    add(
        "crm.person_email",
        "project_id",
        "email",
        format!("'{key}@seed.example'"),
        format!(
            "INSERT INTO crm.person_email (email, match_key, person_id, source, project_id) VALUES ('{key}@seed.example', '{key}@seed.example', '{person}', 'manual', {p})"
        ),
    );
    let t = uid(10, k);
    add(
        "crm.custom_field_def",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO crm.custom_field_def (id, entity_type, key, label, type, position, project_id) VALUES ('{t}', 'company', 'f_{key}_{k}', 'Field', 'text', {n}, {p})"
        ),
    );
    add(
        "crm.web_day_asof",
        "project_id",
        "company_id",
        q(company.clone()),
        format!(
            "INSERT INTO crm.web_day_asof (company_id, day, as_of, project_id) VALUES ('{company}', '2026-11-01', {ts}, {p})"
        ),
    );
    let rule = if k % 2 == 1 {
        "web_buying_signal"
    } else {
        "ab_exposure"
    };
    add(
        "crm.signal_rule",
        "project_id",
        "key",
        format!("'{rule}'"),
        format!(
            "INSERT INTO crm.signal_rule (key, project_id) VALUES ('{rule}', {p}) ON CONFLICT (key) DO UPDATE SET project_id = EXCLUDED.project_id"
        ),
    );
    let t = uid(11, k);
    add(
        "campaigns.campaign",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO campaigns.campaign (id, number, slug, name, type, owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) VALUES ('{t}', {n}, '{key}', 'Seed campaign {key}', 'content', '{U1}', {ts}, '{U1}', {VIA}, {ts}, '{U1}', {VIA}, {p})"
        ),
    );
    let t = uid(12, k);
    add(
        "outreach.draft",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO outreach.draft (id, number, on_behalf_of_user_id, to_addrs, subject, submit_key, request_fingerprint, created_at, updated_at, project_id) VALUES ('{t}', {n}, '{U1}', ARRAY['to@seed.example'], 'Seed draft', 'sk-{key}-{k}', 'fp', {ts}, {ts}, {p})"
        ),
    );
    let t = uid(13, k);
    add(
        "outreach.send_request",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO outreach.send_request (id, sender_user_id, idempotency_key, request_fingerprint, to_addrs, subject, status, created_at, updated_at, project_id) VALUES ('{t}', '{U1}', 'ik-{key}-{k}', 'fp', ARRAY['to@seed.example'], 'Seed send', 'sending', {ts}, {ts}, {p})"
        ),
    );
    let t = uid(14, k);
    add(
        "product.dashboard",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO product.dashboard (id, slug, name, namespace, owner_id, created_at, updated_at, created_by, updated_by, project_id) VALUES ('{t}', '{key}', 'Seed dashboard {key}', 'seed', '{U1}', {ts}, {ts}, '{U1}', '{U1}', {p})"
        ),
    );
    let t = uid(15, k);
    add(
        "product.saved_insight",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO product.saved_insight (id, name, kind, query, namespace, owner_id, created_at, updated_at, created_by, updated_by, project_id) VALUES ('{t}', 'Seed insight {key}', 'trend', '{{}}'::jsonb, 'seed', '{U1}', {ts}, {ts}, '{U1}', '{U1}', {p})"
        ),
    );
    let folder = uid(16, k);
    add(
        "boards.folder",
        "project_id",
        "id",
        q(folder.clone()),
        format!(
            "INSERT INTO boards.folder (id, name, created_at, updated_at, project_id) VALUES ('{folder}', 'Folder {key}', {ts}, {ts}, {p})"
        ),
    );
    let t = uid(17, k);
    add(
        "boards.board",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO boards.board (id, number, title, owner_id, created_at, created_by, created_via, updated_at, updated_by, updated_via, project_id) VALUES ('{t}', {n}, 'Seed board {key}', '{U1}', {ts}, '{U1}', {VIA}, {ts}, '{U1}', {VIA}, {p})"
        ),
    );
    let lp = uid(18, k);
    add(
        "loops.loop",
        "project_id",
        "id",
        q(lp.clone()),
        format!(
            "INSERT INTO loops.loop (id, number, created_at, updated_at, created_by, updated_by, created_via, updated_via, name, owner_id, project_id) VALUES ('{lp}', {n}, {ts}, {ts}, '{U1}', '{U1}', {VIA}, {VIA}, 'Seed loop {key}', '{U1}', {p})"
        ),
    );
    let ver = uid(19, k);
    let t = uid(20, k);
    add(
        "loops.loop_version",
        "id",
        "id",
        q(ver.clone()),
        format!(
            "INSERT INTO loops.loop_version (id, loop_id, version, state, class, created_at, created_by) VALUES ('{ver}', '{lp}', 1, 'draft', 'workflow', {ts}, '{U1}')"
        ),
    );
    add(
        "loops.run",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO loops.run (id, loop_id, loop_version_id, number, trigger_kind, trigger_key, queued_at, project_id) VALUES ('{t}', '{lp}', '{ver}', {n}, 'manual', 'tk-{key}-{k}', {ts}, {p})"
        ),
    );
    let t = uid(21, k);
    add(
        "threads.thread",
        "platform_project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via, title, owner_id, agent, model, platform_project_id) VALUES ('{t}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'Seed thread {key}', '{U1}', 'claude', 'test-model', {p})"
        ),
    );
    let t = uid(22, k);
    add(
        "analytics.property",
        "project_id",
        "slug",
        format!("'{key}'"),
        format!(
            "INSERT INTO analytics.property (slug, name, kind, namespace, created_at, updated_at, project_id) VALUES ('{key}', 'Seed property {key}', 'web', 'seed', {ts}, {ts}, {p})"
        ),
    );
    add(
        "analytics.annotation",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO analytics.annotation (id, kind, at, label, source, origin, created_by, created_at, project_id) VALUES ('{t}', 'release', {ts}, 'Seed annotation {key}', 'manual', 'manual', '{U1}', {ts}, {p})"
        ),
    );
    let t = uid(23, k);
    add(
        "experiments.experiment",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO experiments.experiment (id, number, created_by, updated_by, created_via, updated_via, title, origin_task_id, origin_task_key, owner_id, surface, unit_type, project_id) VALUES ('{t}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, 'Seed experiment {key}', '{t}', 'T-{n}', '{U1}', 'web', 'visitor', {p})"
        ),
    );
    let t = uid(24, k);
    add(
        "experiments.flag",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO experiments.flag (id, number, created_by, updated_by, created_via, updated_via, key, type, default_value, project_id) VALUES ('{t}', {n}, '{U1}', '{U1}', {VIA}, {VIA}, '{key}', 'boolean', 'false'::jsonb, {p})"
        ),
    );
    let t = uid(25, k);
    add(
        "experiments.layer",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO experiments.layer (id, key, salt, property_id, project_id) VALUES ('{t}', '{key}', '0123456789abcdef', 1, {p})"
        ),
    );
    let t = uid(26, k);
    add(
        "revenue.source",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id) VALUES ('{t}', 'src_{k}', 'Seed source {key}', '{t}', 'acct_seed_{k}', '2026-01-01', 'USD', 'UTC', {p})"
        ),
    );
    let t = uid(27, k);
    add(
        "meetings.series",
        "project_id",
        "id",
        q(t.clone()),
        format!(
            "INSERT INTO meetings.series (id, ical_uid, title, project_id) VALUES ('{t}', 'ical-{key}-{k}@seed.example', 'Seed series {key}', {p})"
        ),
    );
    v
}

/// Inserts the rows; the compatibility triggers stamp the first project on tasks, labels, task
/// types, notes and threads, so a null project is written with a following `UPDATE`.
async fn insert_rows(conn: &mut PgConnection, rows: &[Row], null: bool) {
    for r in rows {
        // The pseudo-table loops.loop_version has no project column to null.
        query(sqlx::AssertSqlSafe(r.insert.clone()))
            .execute(&mut *conn)
            .await
            .unwrap_or_else(|e| panic!("{}: {e}", r.table));
        if null && r.table != "loops.loop_version" {
            query(sqlx::AssertSqlSafe(format!(
                "UPDATE {} SET {} = NULL WHERE {} = {}",
                r.table, r.column, r.pk, r.key
            )))
            .execute(&mut *conn)
            .await
            .unwrap();
        }
    }
}

/// The upgraded owner database: rows with a null project (`alpha`) and rows already in the first
/// project (`beta`) in every table of the scope, the old uniques in place.
async fn seed(conn: &mut PgConnection) {
    query(USERS).execute(&mut *conn).await.unwrap();
    insert_rows(conn, &rows("NULL", 1, "alpha", U1), true).await;
    insert_rows(conn, &rows(&format!("'{DEFAULT}'"), 2, "beta", U2), false).await;
}

type Snapshot = Vec<(String, Option<String>)>;

/// Every row of `table` as (the row without `column`, the project), in a fixed order.
async fn snapshot(conn: &mut PgConnection, table: &str, column: &str) -> Snapshot {
    // PJ8e drops the old Threads-project `project_id` of these two tables (the scope column is
    // `platform_project_id`), so the comparison leaves it out on both sides.
    let old = if matches!(table, "tasks.task" | "threads.thread") {
        " - 'project_id'"
    } else {
        ""
    };
    let sql = format!(
        "SELECT (to_jsonb(t) - '{column}'{old})::text, to_jsonb(t) ->> '{column}' FROM {table} t ORDER BY 1"
    );
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(conn)
        .await
        .unwrap()
}

async fn snapshots(conn: &mut PgConnection) -> Vec<(&'static str, Snapshot)> {
    let mut out = Vec::new();
    for (table, column) in SCOPE.iter() {
        out.push((*table, snapshot(conn, table, column).await));
    }
    out
}

async fn nullable(conn: &mut PgConnection, table: &str, column: &str) -> bool {
    let (schema, name) = table.split_once('.').unwrap();
    let flag: String = query_scalar(
        "SELECT is_nullable FROM information_schema.columns WHERE table_schema = $1 AND table_name = $2 AND column_name = $3",
    )
    .bind(schema)
    .bind(name)
    .bind(column)
    .fetch_one(conn)
    .await
    .unwrap();
    flag == "YES"
}

async fn relation_exists(conn: &mut PgConnection, schema: &str, name: &str) -> bool {
    query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = $2)",
    )
    .bind(schema)
    .bind(name)
    .fetch_one(conn)
    .await
    .unwrap()
}

async fn run(
    db: &TestDb,
    plan: &MigrationPlan,
) -> Result<wrapt_db::migrate::MigrationReport, MigrateError> {
    let mut conn = db.connect_admin().await.unwrap();
    let out = run_all(&mut conn, plan).await;
    let _ = conn.close().await;
    out
}

/// A database with the tables of every plugin, also when the tests run on the core's database.
async fn full_db() -> TestDb {
    TestDb::with_plan(&workspace_plan().await.unwrap())
        .await
        .unwrap()
}

async fn upgraded_db() -> (TestDb, MigrationPlan, MigrationPlan) {
    assert!(
        wave_files().await > 0,
        "the contract wave has no migration files"
    );
    let pre = pre_contract_plan().await;
    let full = workspace_plan().await.unwrap();
    let db = TestDb::with_plan(&pre).await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    seed(&mut conn).await;
    conn.close().await.unwrap();
    (db, pre, full)
}

#[tokio::test]
async fn the_contract_finishes_the_backfill_and_keeps_every_row() {
    let (db, pre, full) = upgraded_db().await;
    let mut conn = db.connect_admin().await.unwrap();

    // Before: the columns are nullable and the seeded null rows exist in every table.
    for (table, column) in SCOPE {
        assert!(
            nullable(&mut conn, table, column).await,
            "{table} nullable before"
        );
        let nulls: i64 = query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE {column} IS NULL"
        )))
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert!(nulls > 0, "{table} has no null row to backfill");
    }
    for (schema, name) in DROPPED {
        assert!(
            relation_exists(&mut conn, schema, name).await,
            "{schema}.{name} before"
        );
    }
    let before = snapshots(&mut conn).await;
    drop(pre);

    let report = run(&db, &full).await.unwrap();
    assert!(
        report
            .migrators
            .iter()
            .map(|m| m.applied.len())
            .sum::<usize>()
            >= wave_files().await,
        "the wave was not applied"
    );

    // Columns NOT NULL.
    for (table, column) in SCOPE {
        assert!(
            !nullable(&mut conn, table, column).await,
            "{table}.{column} not null after"
        );
    }
    // Nothing lost, nothing changed but the null project.
    let after = snapshots(&mut conn).await;
    assert_eq!(before.len(), after.len());
    for ((table, b), (_, a)) in before.iter().zip(&after) {
        let expected: Snapshot = b
            .iter()
            .map(|(row, project)| {
                let project = if SCOPE.iter().any(|(t, _)| t == table) {
                    project.clone().or_else(|| Some(DEFAULT.to_owned()))
                } else {
                    project.clone()
                };
                (row.clone(), project)
            })
            .collect();
        assert_eq!(&expected, a, "{table}: rows changed by the contract");
    }
    // The seeded rows really were of both kinds.
    let (_, pipelines) = after.iter().find(|(t, _)| *t == "crm.pipeline").unwrap();
    assert!(pipelines.iter().all(|(_, p)| p.as_deref() == Some(DEFAULT)));

    // Foreign keys validated.
    for (table, fk) in FKS {
        let validated: bool = query_scalar(
            "SELECT convalidated FROM pg_constraint WHERE conrelid = $1::regclass AND conname = $2",
        )
        .bind(*table)
        .bind(*fk)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert!(validated, "{table} {fk} is still NOT VALID");
    }
    // Old uniques gone, the per-project ones present and valid.
    for (schema, name) in DROPPED {
        assert!(
            !relation_exists(&mut conn, schema, name).await,
            "{schema}.{name} still there"
        );
    }
    for (schema, name) in KEPT {
        let valid: Option<bool> = query_scalar(
            "SELECT i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = $1 AND c.relname = $2",
        )
        .bind(*schema)
        .bind(*name)
        .fetch_optional(&mut conn)
        .await
        .unwrap();
        assert_eq!(valid, Some(true), "{schema}.{name} missing or invalid");
    }
    // Dropping a primary key keeps the key columns NOT NULL.
    assert!(!nullable(&mut conn, "crm.company_domain", "domain").await);
    assert!(!nullable(&mut conn, "crm.person_email", "email").await);
    assert!(!nullable(&mut conn, "tasks.task_type", "key").await);
    assert!(!nullable(&mut conn, "tasks.type_field", "type_key").await);
    assert!(!nullable(&mut conn, "tasks.type_field", "field_key").await);
    // PJ8c types fk: the catalog tables have per-project primary keys, and a mapping always
    // carries its project.
    for (table, columns) in [
        ("tasks.task_type", "project_id,key"),
        ("tasks.type_field", "project_id,type_key,field_key"),
    ] {
        let found: Option<String> = query_scalar(
            "SELECT string_agg(a.attname::text, ',' ORDER BY k.ord) FROM pg_constraint c CROSS JOIN LATERAL unnest(c.conkey) WITH ORDINALITY k(attnum, ord) JOIN pg_attribute a ON a.attrelid = c.conrelid AND a.attnum = k.attnum WHERE c.conrelid = $1::regclass AND c.contype = 'p'",
        )
        .bind(table)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(found.as_deref(), Some(columns), "{table} primary key");
    }
    assert!(!nullable(&mut conn, "tasks.type_field", "project_id").await);
    // PJ8e dropped the tasks and threads compatibility triggers; the Notes ones stay (PJ8-notes).
    let triggers: i64 = query_scalar(
        "SELECT count(*) FROM pg_trigger WHERE tgname IN ('space_stamp_project', 'note_stamp_project') AND NOT tgisinternal",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(triggers, 2);

    // A second run changes nothing.
    let again = run(&db, &full).await.unwrap();
    assert!(
        again.migrators.iter().all(|m| m.applied.is_empty()),
        "{again:?}"
    );
    let _ = conn.close().await;
    db.close().await.unwrap();
}

/// Statements of `rows(NULL, ..)` for the tables that carry no insert trigger.
fn null_inserts() -> Vec<Row> {
    const TRIGGERED: &[&str] = &[
        "tasks.task",
        "tasks.label",
        "tasks.task_type",
        "tasks.custom_field_def",
        "notes.space",
        "notes.note",
        "threads.thread",
        "loops.loop_version",
    ];
    rows("NULL", 3, "gamma", U1)
        .into_iter()
        .filter(|r| !TRIGGERED.contains(&r.table))
        .collect()
}

async fn sqlstate(conn: &mut PgConnection, sql: &str) -> Option<String> {
    let result = raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(&mut *conn)
        .await;
    let _ = raw_sql("ROLLBACK").execute(&mut *conn).await;
    match result {
        Ok(_) => None,
        Err(sqlx::Error::Database(e)) => e.code().map(|c| c.to_string()),
        Err(e) => panic!("{e}"),
    }
}

#[tokio::test]
async fn a_null_project_is_refused_after_the_contract() {
    let db = full_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    for r in null_inserts() {
        let state = sqlstate(&mut conn, &r.insert).await;
        assert_eq!(state.as_deref(), Some("23502"), "{}: {}", r.table, r.insert);
    }
    let _ = conn.close().await;
    db.close().await.unwrap();
}

#[tokio::test]
async fn with_one_project_the_per_project_uniques_equal_the_global_ones() {
    let db = full_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    query(USERS).execute(&mut conn).await.unwrap();
    query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO projects.project (id, slug, name) VALUES ('{SECOND}', 'second', 'Second')"
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    let first = format!("'{DEFAULT}'");
    insert_rows(&mut conn, &rows(&first, 1, "dup", U1), false).await;

    // The same value in the same project is refused, table by table.
    for table in [
        "tasks.label",
        "crm.company_domain",
        "crm.person_email",
        "crm.pipeline",
        "product.dashboard",
        "campaigns.campaign",
        "analytics.property",
        "experiments.flag",
        "experiments.layer",
    ] {
        let repeat = rows(&first, 2, "dup", U2)
            .into_iter()
            .find(|r| r.table == table)
            .unwrap();
        let state = sqlstate(&mut conn, &repeat.insert).await;
        assert_eq!(
            state.as_deref(),
            Some("23505"),
            "{table}: {}",
            repeat.insert
        );
    }
    // The same values in a second project are accepted.
    insert_rows(
        &mut conn,
        &rows(&format!("'{SECOND}'"), 3, "dup", U1),
        false,
    )
    .await;
    let labels: i64 = query_scalar("SELECT count(*) FROM tasks.label WHERE name = 'dup'")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(labels, 2);
    for (table, column, value) in [
        ("analytics.property", "slug", "dup"),
        ("experiments.flag", "key", "dup"),
        ("experiments.layer", "key", "dup"),
    ] {
        let n: i64 = query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM {table} WHERE {column} = '{value}'"
        )))
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert_eq!(n, 2, "{table}: a second project may reuse the value");
    }
    let _ = conn.close().await;
    db.close().await.unwrap();
}

/// Runs the full plan while `hold` is open on a second connection: it must fail on the lock, the
/// module's earlier statements must be rolled back, and a rerun after the release must succeed.
async fn refuses_while_held(hold: &str) {
    let (db, _pre, full) = upgraded_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    let pipeline_nulls: i64 =
        query_scalar("SELECT count(*) FROM crm.pipeline WHERE project_id IS NULL")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert!(pipeline_nulls > 0);

    let mut holder = db.connect_admin().await.unwrap();
    raw_sql("BEGIN").execute(&mut holder).await.unwrap();
    raw_sql(sqlx::AssertSqlSafe(hold.to_owned()))
        .execute(&mut holder)
        .await
        .unwrap();

    let err = run(&db, &full).await.unwrap_err();
    match &err {
        MigrateError::Migration { schema, .. } => assert_eq!(schema, "crm", "{err}"),
        other => panic!("unexpected error: {other}"),
    }
    assert!(err.to_string().contains("lock timeout"), "{err}");

    // Nothing of the crm contract is half-applied: pipeline comes before the locked table in the
    // same file, and its backfill and constraint are rolled back with it.
    assert!(nullable(&mut conn, "crm.pipeline", "project_id").await);
    let now: i64 = query_scalar("SELECT count(*) FROM crm.pipeline WHERE project_id IS NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        now, pipeline_nulls,
        "the failed file left a backfill behind"
    );
    assert!(nullable(&mut conn, "crm.company", "project_id").await);

    raw_sql("ROLLBACK").execute(&mut holder).await.unwrap();
    let _ = holder.close().await;
    run(&db, &full).await.unwrap();
    for (table, column) in SCOPE {
        assert!(
            !nullable(&mut conn, table, column).await,
            "{table} after the rerun"
        );
    }
    let _ = conn.close().await;
    db.close().await.unwrap();
}

#[tokio::test]
async fn a_locked_table_refuses_the_contract_and_a_rerun_succeeds() {
    refuses_while_held("LOCK TABLE crm.company IN ACCESS EXCLUSIVE MODE").await;
}

#[tokio::test]
async fn a_null_row_that_cannot_be_backfilled_refuses_the_contract() {
    refuses_while_held("UPDATE crm.company_domain SET source = source WHERE project_id IS NULL")
        .await;
}

/// PJ8h-2 drops the global Revenue source key: a key is unique per project (`source_project_key`),
/// the warehouse identity is `source_warehouse_id_key`. The same key in another project is
/// accepted, in the same project refused; the deployed N-1 seed arbiter `(project_id, key)` works.
#[tokio::test]
async fn the_revenue_source_key_is_unique_per_project() {
    let db = full_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    query(USERS).execute(&mut conn).await.unwrap();
    query(sqlx::AssertSqlSafe(format!(
        "INSERT INTO projects.project (id, slug, name) VALUES ('{SECOND}', 'second', 'Second')"
    )))
    .execute(&mut conn)
    .await
    .unwrap();
    assert!(!relation_exists(&mut conn, "revenue", "source_key_key").await);
    assert!(relation_exists(&mut conn, "revenue", "source_project_key").await);
    assert!(relation_exists(&mut conn, "revenue", "source_warehouse_id_key").await);
    let first = rows(&format!("'{DEFAULT}'"), 1, "one", U1)
        .into_iter()
        .find(|r| r.table == "revenue.source")
        .unwrap();
    query(sqlx::AssertSqlSafe(first.insert.clone()))
        .execute(&mut conn)
        .await
        .unwrap();
    // The same key in another project (other connection and account) is accepted.
    let other = format!(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id) VALUES ('{}', 'src_1', 'Other', '{}', 'acct_other', '2026-01-01', 'USD', 'UTC', '{SECOND}')",
        uid(26, 9),
        uid(26, 9)
    );
    assert_eq!(sqlstate(&mut conn, &other).await, None);
    // The same key in the same project is refused by the per-project unique.
    let same = format!(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id) VALUES ('{}', 'src_1', 'Dup', '{}', 'acct_dup', '2026-01-01', 'USD', 'UTC', '{SECOND}')",
        uid(26, 7),
        uid(26, 7)
    );
    assert_eq!(sqlstate(&mut conn, &same).await.as_deref(), Some("23505"));
    // The deployed N-1 seed arbiter (project_id, key) resolves.
    let seed = format!(
        "INSERT INTO revenue.source (id, key, label, connection_id, stripe_account_id, api_version, currency, reporting_timezone, project_id) VALUES ('{}', 'src_1', 'Again', '{}', 'acct_again', '2026-01-01', 'USD', 'UTC', '{DEFAULT}') ON CONFLICT (project_id, key) DO NOTHING",
        uid(26, 8),
        uid(26, 8)
    );
    assert_eq!(sqlstate(&mut conn, &seed).await, None);
    // Existing rows survive.
    let count: i64 = query_scalar("SELECT count(*) FROM revenue.source WHERE key = 'src_1'")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(count, 2);
    let _ = conn.close().await;
    db.close().await.unwrap();
}

/// A table of the PJ8b wave (Revenue) held under a lock: the contract refuses on the lock, the
/// file's backfill is rolled back with it, and a rerun after the release succeeds.
#[tokio::test]
async fn a_locked_pj8b_table_refuses_the_contract_and_a_rerun_succeeds() {
    let (db, _pre, full) = upgraded_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    let nulls: i64 = query_scalar("SELECT count(*) FROM revenue.source WHERE project_id IS NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(nulls > 0);

    let mut holder = db.connect_admin().await.unwrap();
    raw_sql("BEGIN").execute(&mut holder).await.unwrap();
    raw_sql("LOCK TABLE revenue.source IN ACCESS EXCLUSIVE MODE")
        .execute(&mut holder)
        .await
        .unwrap();

    let err = run(&db, &full).await.unwrap_err();
    match &err {
        MigrateError::Migration { schema, .. } => assert_eq!(schema, "revenue", "{err}"),
        other => panic!("unexpected error: {other}"),
    }
    assert!(err.to_string().contains("lock timeout"), "{err}");
    assert!(nullable(&mut conn, "revenue.source", "project_id").await);

    raw_sql("ROLLBACK").execute(&mut holder).await.unwrap();
    let _ = holder.close().await;
    run(&db, &full).await.unwrap();
    assert!(!nullable(&mut conn, "revenue.source", "project_id").await);
    let left: i64 = query_scalar("SELECT count(*) FROM revenue.source WHERE project_id IS NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(left, 0);
    let _ = conn.close().await;
    db.close().await.unwrap();
}

/// PJ8e: the old `project_id` of tasks and threads, their indexes, the foreign key to
/// `threads.project`, the PJ3 stamping triggers and their functions are gone after the whole
/// plan. Rows survive the drop.
#[tokio::test]
async fn pj8e_drops_the_old_project_columns_indexes_triggers_and_functions() {
    let (db, pre, full) = upgraded_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    drop(pre);
    // Before: everything exists (the pre-contract plan leaves the PJ8e files out).
    async fn old_columns(conn: &mut PgConnection) -> i64 {
        query_scalar(
            "SELECT count(*) FROM information_schema.columns WHERE column_name = 'project_id' AND ((table_schema = 'tasks' AND table_name = 'task') OR (table_schema = 'threads' AND table_name = 'thread'))",
        )
        .fetch_one(conn)
        .await
        .unwrap()
    }
    assert_eq!(old_columns(&mut conn).await, 2, "before");
    assert!(relation_exists(&mut conn, "tasks", "task_project").await);
    assert!(relation_exists(&mut conn, "threads", "thread_project").await);
    let tasks_before: i64 = query_scalar("SELECT count(*) FROM tasks.task")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    let threads_before: i64 = query_scalar("SELECT count(*) FROM threads.thread")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(tasks_before > 0 && threads_before > 0);

    run(&db, &full).await.unwrap();

    assert_eq!(old_columns(&mut conn).await, 0, "columns still there");
    // the scope columns stay
    for (table, column) in [
        ("tasks.task", "platform_project_id"),
        ("threads.thread", "platform_project_id"),
        ("tasks.label", "project_id"),
        ("tasks.task_type", "project_id"),
        ("tasks.custom_field_def", "project_id"),
    ] {
        let (schema, name) = table.split_once('.').unwrap();
        let there: bool = query_scalar(
            "SELECT EXISTS (SELECT 1 FROM information_schema.columns WHERE table_schema = $1 AND table_name = $2 AND column_name = $3)",
        )
        .bind(schema)
        .bind(name)
        .bind(column)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        assert!(there, "{table}.{column} must stay");
    }
    assert!(!relation_exists(&mut conn, "tasks", "task_project").await);
    assert!(!relation_exists(&mut conn, "threads", "thread_project").await);
    // no foreign key from threads.thread to threads.project is left
    let fks: i64 = query_scalar(
        "SELECT count(*) FROM pg_constraint c JOIN pg_class t ON t.oid = c.confrelid JOIN pg_namespace n ON n.oid = t.relnamespace WHERE c.contype = 'f' AND c.conrelid = 'threads.thread'::regclass AND n.nspname = 'threads' AND t.relname = 'project'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(fks, 0);
    // no stamping trigger on the two modules' tables, no stamping function
    let triggers: Vec<String> = query_scalar(
        "SELECT tgname FROM pg_trigger WHERE NOT tgisinternal AND (tgname LIKE '%\\_stamp\\_project' OR tgname = 'thread_platform_project_default')",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    // the Notes triggers keep the same suffix pattern; only the tasks and threads ones must go
    let own: Vec<_> = triggers
        .iter()
        .filter(|t| !matches!(t.as_str(), "space_stamp_project" | "note_stamp_project"))
        .collect();
    assert!(own.is_empty(), "{own:?}");
    let functions: i64 = query_scalar(
        "SELECT count(*) FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace WHERE (n.nspname = 'tasks' AND p.proname IN ('stamp_project', 'stamp_platform_project')) OR (n.nspname = 'threads' AND p.proname = 'thread_platform_project_default')",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(functions, 0);
    // rows survive
    let tasks_after: i64 = query_scalar("SELECT count(*) FROM tasks.task")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    let threads_after: i64 = query_scalar("SELECT count(*) FROM threads.thread")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!((tasks_after, threads_after), (tasks_before, threads_before));
    // Inserts that name only the scope column work, and without a project they are refused
    // (the column is NOT NULL and no trigger stamps it any more).
    let refused = query(
        "INSERT INTO threads.thread (id, number, created_by, updated_by, created_via, updated_via, title, owner_id, agent, model) VALUES ('0193bbbb-0000-7000-8000-0000000000aa', 990001, $1::uuid, $1::uuid, '{\"kind\":\"test\"}'::jsonb, '{\"kind\":\"test\"}'::jsonb, 'No project', $1::uuid, 'claude', 'test-model')",
    )
    .bind(U1)
    .execute(&mut conn)
    .await;
    assert!(
        refused.is_err(),
        "a thread without a project must be refused"
    );
    let _ = conn.close().await;
    db.close().await.unwrap();
}

/// PJ8g: the legacy Threads project tables (`project`, `project_repo`, `project_skill`) are gone
/// with their indexes and foreign keys; the live platform-project skillset and the threads stay.
#[tokio::test]
async fn pj8g_drops_the_legacy_threads_project_tables() {
    let (db, pre, full) = upgraded_db().await;
    let mut conn = db.connect_admin().await.unwrap();
    drop(pre);
    let project = "0193cccc-0000-7000-8000-000000000001";
    let skill = "0193cccc-0000-7000-8000-000000000002";
    for sql in [
        format!(
            "INSERT INTO threads.project (id, name, created_by, updated_by) VALUES ('{project}', 'Legacy site', '{U1}', '{U1}')"
        ),
        format!(
            "INSERT INTO threads.project_repo (project_id, position, repo, base_branch) VALUES ('{project}', 0, 'acme/app', 'main'), ('{project}', 1, 'acme/docs', 'trunk')"
        ),
        format!(
            "INSERT INTO threads.skill (id, name, description, created_by, updated_by) VALUES ('{skill}', 'triage', 'Triage a report', '{U1}', '{U1}')"
        ),
        format!(
            "INSERT INTO threads.project_skill (project_id, position, skill_id) VALUES ('{project}', 0, '{skill}')"
        ),
        format!(
            "INSERT INTO threads.project_skillset (platform_project_id, position, skill_id) VALUES ('{DEFAULT}', 0, '{skill}')"
        ),
    ] {
        query(sqlx::AssertSqlSafe(sql))
            .execute(&mut conn)
            .await
            .unwrap();
    }
    let tables = ["project", "project_repo", "project_skill"];
    for table in tables {
        assert!(
            relation_exists(&mut conn, "threads", table).await,
            "{table} before"
        );
    }
    let threads_before: i64 = query_scalar("SELECT count(*) FROM threads.thread")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(threads_before > 0);

    run(&db, &full).await.unwrap();

    for table in tables {
        assert!(
            !relation_exists(&mut conn, "threads", table).await,
            "{table} still there"
        );
    }
    // their indexes are gone with them
    for index in [
        "project_live_name",
        "project_repo_order",
        "project_skill_order",
    ] {
        assert!(
            !relation_exists(&mut conn, "threads", index).await,
            "{index} still there"
        );
    }
    // no table of the threads schema is named like a legacy table, and no foreign key points at one
    let left: i64 = query_scalar(
        "SELECT count(*) FROM pg_tables WHERE schemaname = 'threads' AND tablename IN ('project', 'project_repo', 'project_skill')",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(left, 0);
    // the live tables stay
    let skillset: i64 = query_scalar("SELECT count(*) FROM threads.project_skillset")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(skillset, 1);
    let skills: i64 = query_scalar("SELECT count(*) FROM threads.skill")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(skills, 1);
    let threads_after: i64 = query_scalar("SELECT count(*) FROM threads.thread")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(threads_after, threads_before);
    let _ = conn.close().await;
    db.close().await.unwrap();
}
