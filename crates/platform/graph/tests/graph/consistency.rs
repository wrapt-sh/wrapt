//! `Graph::check_consistency` and the maintenance jobs (plan D15, T16). The test sources take
//! titles from the module tables and keys, ACLs and states from a copy captured at registration,
//! so the expectations do not come from the registry under test. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::stream::BoxStream;
use futures_util::{StreamExt, stream};
use serde_json::json;
use sqlx::{AssertSqlSafe, PgPool, query};
use support::write::{new_gadget, new_widget, restricted};
use support::{GraphDb, gadgets_tx, graph_db, user_ctx, widgets_tx};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_core::time::Timestamp;
use wrapt_graph::{
    Acl, ConsistencyReport, EntityKey, EntityMeta, EntityState, GraphError, MismatchField,
    NewChild, RegistrySource, consistency_job, consistency_schedule, mentions_rederive_job,
};
use wrapt_jobs::{Generation, JobDraft, Jobs, QueueSpec};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
use wrapt_testkit::manual_clock;

/// What the test registered, captured at registration and never read back from the registry.
#[derive(Clone)]
struct Expected {
    id: Uuid,
    key: EntityKey,
    chip_state: Option<String>,
    acl: Acl,
    state: EntityState,
}

/// A module's source: titles come from its own table, everything else from `expected`.
struct TableSource {
    pool: PgPool,
    module: &'static str,
    table: &'static str,
    title_column: &'static str,
    expected: Vec<Expected>,
}

impl RegistrySource for TableSource {
    fn module(&self) -> &str {
        self.module
    }

    fn registry_rows(
        &self,
        _since: Option<Timestamp>,
    ) -> BoxStream<'_, Result<EntityMeta, GraphError>> {
        let sql = format!(
            "SELECT {} FROM {} WHERE id = $1",
            self.title_column, self.table
        );
        let rows = async move {
            let mut out = Vec::new();
            for e in &self.expected {
                let title: Option<String> = sqlx::query_scalar(AssertSqlSafe(sql.clone()))
                    .bind(e.id)
                    .fetch_optional(&self.pool)
                    .await
                    .map_err(GraphError::from)
                    .unwrap();
                // a module row that is gone is not listed
                let Some(title) = title else { continue };
                out.push(Ok(EntityMeta {
                    id: e.id,
                    key: e.key.clone(),
                    title,
                    chip_state: e.chip_state.clone(),
                    acl: e.acl.clone(),
                    state: e.state,
                    updated_at: "2026-01-01T00:00:00Z".parse().unwrap(),
                }));
            }
            out
        };
        stream::once(rows).flat_map(stream::iter).boxed()
    }
}

struct Env {
    g: GraphDb,
    widgets: Vec<Expected>,
    gadgets: Vec<Expected>,
}

impl Env {
    fn sources(&self) -> Vec<Arc<dyn RegistrySource>> {
        let pool = self.g.test.admin().clone();
        vec![
            Arc::new(TableSource {
                pool: pool.clone(),
                module: "widgets",
                table: "fx_widgets.widget",
                title_column: "title",
                expected: self.widgets.clone(),
            }),
            Arc::new(TableSource {
                pool,
                module: "gadgets",
                table: "fx_gadgets.gadget",
                title_column: "label",
                expected: self.gadgets.clone(),
            }),
        ]
    }

    async fn check(&self) -> ConsistencyReport {
        self.g
            .graph
            .check_consistency(self.g.test.db(), &user_ctx("alice"), &self.sources())
            .await
            .unwrap()
    }
}

async fn add_widget(g: &GraphDb, title: &str, acl: Acl) -> Expected {
    let mut tx = widgets_tx(g, "alice").await;
    let mut e = new_widget(title);
    e.acl = acl.clone();
    let id = e.id;
    let key = g.graph.register_entity(&mut tx, e).await.unwrap();
    query("INSERT INTO fx_widgets.widget (id, title) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Expected {
        id,
        key: EntityKey::Key(key),
        chip_state: None,
        acl,
        state: EntityState::Active,
    }
}

async fn add_part(g: &GraphDb, parent: &Expected, title: &str) -> Expected {
    let mut tx = widgets_tx(g, "alice").await;
    let id = Uuid::now_v7();
    let (_, child) = g
        .graph
        .register_child(
            &mut tx,
            NewChild {
                id,
                parent: parent.id,
                kind: "part".into(),
                title: title.into(),
                chip_state: Some("new".into()),
                acl: parent.acl.clone(),
            },
        )
        .await
        .unwrap();
    query("INSERT INTO fx_widgets.widget (id, title) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let EntityKey::Key(parent_key) = &parent.key else {
        panic!("a keyed parent");
    };
    Expected {
        id,
        key: EntityKey::Child {
            parent: *parent_key,
            child,
        },
        chip_state: Some("new".into()),
        acl: parent.acl.clone(),
        state: EntityState::Active,
    }
}

async fn add_gadget(g: &GraphDb, title: &str) -> Expected {
    let mut tx = gadgets_tx(g, "alice").await;
    let mut e = new_gadget(title);
    e.acl = Acl::org();
    let id = e.id;
    let key = g.graph.register_entity(&mut tx, e).await.unwrap();
    query("INSERT INTO fx_gadgets.gadget (id, label) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    Expected {
        id,
        key: EntityKey::Key(key),
        chip_state: None,
        acl: Acl::org(),
        state: EntityState::Active,
    }
}

/// Two widgets (one restricted), a part of the first, and two gadgets.
async fn env() -> Env {
    let g = graph_db().await;
    let owner = Uuid::from_u128(3);
    let w1 = add_widget(&g, "First widget", Acl::org()).await;
    let w2 = add_widget(
        &g,
        "Second widget",
        restricted(&[owner, Uuid::from_u128(4)], Some(DataClass::CrmPii)),
    )
    .await;
    let part = add_part(&g, &w1, "Bolt").await;
    let g1 = add_gadget(&g, "First gadget").await;
    let g2 = add_gadget(&g, "Second gadget").await;
    Env {
        g,
        widgets: vec![w1, w2, part],
        gadgets: vec![g1, g2],
    }
}

fn only_difference(report: &ConsistencyReport, module: &str) -> (usize, usize, usize) {
    let m = report.module(module).unwrap();
    (m.missing.len(), m.mismatched.len(), m.orphaned.len())
}

#[tokio::test]
async fn a_consistent_graph_reports_no_difference() {
    let e = env().await;
    let report = e.check().await;
    assert!(report.is_consistent(), "{report:#?}");
    assert_eq!(report.module("widgets").unwrap().checked, 3);
    assert_eq!(report.module("gadgets").unwrap().checked, 2);
    assert_eq!(report.checked(), 5);
    assert_eq!(report.modules.len(), 2);
}

#[tokio::test]
async fn a_rename_in_the_module_table_is_one_title_mismatch() {
    let e = env().await;
    query("UPDATE fx_widgets.widget SET title = 'Renamed' WHERE id = $1")
        .bind(e.widgets[1].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let report = e.check().await;
    let w = report.module("widgets").unwrap();
    assert_eq!(w.checked, 3);
    assert!(w.missing.is_empty() && w.orphaned.is_empty());
    assert_eq!(w.mismatched.len(), 1, "{report:#?}");
    assert_eq!(w.mismatched[0].id, e.widgets[1].id);
    assert_eq!(w.mismatched[0].fields, vec![MismatchField::Title]);
    assert!(report.module("gadgets").unwrap().is_consistent());
}

#[tokio::test]
async fn a_source_row_never_registered_is_missing() {
    let mut e = env().await;
    let ghost = Expected {
        id: Uuid::now_v7(),
        key: EntityKey::Key("WG-99".parse().unwrap()),
        chip_state: None,
        acl: Acl::org(),
        state: EntityState::Active,
    };
    query("INSERT INTO fx_widgets.widget (id, title) VALUES ($1, 'Ghost')")
        .bind(ghost.id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    e.widgets.push(ghost.clone());
    let report = e.check().await;
    let w = report.module("widgets").unwrap();
    assert_eq!(w.checked, 4);
    assert_eq!(w.missing, vec![ghost.id]);
    assert_eq!(only_difference(&report, "widgets"), (1, 0, 0));
    assert!(report.module("gadgets").unwrap().is_consistent());
}

#[tokio::test]
async fn a_registry_row_without_a_module_row_is_orphaned() {
    let e = env().await;
    query("DELETE FROM fx_gadgets.gadget WHERE id = $1")
        .bind(e.gadgets[0].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let report = e.check().await;
    let m = report.module("gadgets").unwrap();
    assert_eq!(m.checked, 1);
    assert_eq!(m.orphaned, vec![e.gadgets[0].id]);
    assert_eq!(only_difference(&report, "gadgets"), (0, 0, 1));
    assert!(report.module("widgets").unwrap().is_consistent());
}

#[tokio::test]
async fn external_rows_and_merged_rows_are_never_orphans() {
    let e = env().await;
    support::write::external(&e.g, "acct_1").await;
    let spare = support::write::gadget(&e.g, "Merged away").await.0;
    support::write::set_state(&e.g, spare, "merged", Some(e.gadgets[0].id)).await;
    let report = e.check().await;
    assert!(report.is_consistent(), "{report:#?}");
}

#[tokio::test]
async fn an_acl_or_state_changed_in_the_registry_only_is_reported() {
    let e = env().await;
    query("UPDATE graph.entity SET visibility = 'restricted' WHERE id = $1")
        .bind(e.widgets[0].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    query("UPDATE graph.entity SET state = 'archived' WHERE id = $1")
        .bind(e.gadgets[1].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    query("UPDATE graph.entity SET chip_state = 'open' WHERE id = $1")
        .bind(e.gadgets[0].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let report = e.check().await;
    let w = &report.module("widgets").unwrap().mismatched;
    assert_eq!(w.len(), 1, "{report:#?}");
    assert_eq!(
        (w[0].id, w[0].fields.clone()),
        (e.widgets[0].id, vec![MismatchField::Acl])
    );
    let gd = &report.module("gadgets").unwrap().mismatched;
    assert_eq!(gd.len(), 2, "{report:#?}");
    let of = |id: Uuid| gd.iter().find(|m| m.id == id).unwrap().fields.clone();
    assert_eq!(of(e.gadgets[0].id), vec![MismatchField::Chip]);
    assert_eq!(of(e.gadgets[1].id), vec![MismatchField::State]);
    assert_eq!(MismatchField::Acl.as_str(), "acl");
    assert_eq!(MismatchField::State.as_str(), "state");
}

#[tokio::test]
async fn data_class_and_principal_changes_are_acl_mismatches() {
    let e = env().await;
    query("UPDATE graph.entity SET data_class = NULL WHERE id = $1")
        .bind(e.widgets[1].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let report = e.check().await;
    let w = &report.module("widgets").unwrap().mismatched;
    assert_eq!(w.len(), 1, "{report:#?}");
    assert_eq!(
        (w[0].id, w[0].fields.clone()),
        (e.widgets[1].id, vec![MismatchField::Acl])
    );
}

#[tokio::test]
async fn principals_in_a_different_order_are_equal() {
    let mut e = env().await;
    // the source lists the same principals reversed (and one twice)
    let a = Uuid::from_u128(3);
    let b = Uuid::from_u128(4);
    e.widgets[1].acl.principals = vec![b, a, b];
    let report = e.check().await;
    assert!(report.is_consistent(), "{report:#?}");
    // and the registry holding a different order is equal too
    query("UPDATE graph.entity SET acl_principals = ARRAY[$2, $3]::uuid[] WHERE id = $1")
        .bind(e.widgets[1].id)
        .bind(b)
        .bind(a)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    assert!(e.check().await.is_consistent());
}

#[tokio::test]
async fn a_wrong_key_is_a_key_mismatch() {
    let mut e = env().await;
    e.widgets[0].key = EntityKey::Key("WG-77".parse().unwrap());
    let report = e.check().await;
    let w = &report.module("widgets").unwrap().mismatched;
    assert_eq!(w.len(), 1);
    assert_eq!(w[0].fields, vec![MismatchField::Key]);
}

#[tokio::test]
async fn more_rows_than_one_batch_are_compared_in_full() {
    let mut e = env().await;
    // 1000 source rows, all missing from the registry, spread over two 500-row batches
    for n in 0..1000_u32 {
        let id = Uuid::now_v7();
        e.widgets.push(Expected {
            id,
            key: EntityKey::Key(format!("WG-{}", 1000 + n).parse().unwrap()),
            chip_state: None,
            acl: Acl::org(),
            state: EntityState::Active,
        });
    }
    query("INSERT INTO fx_widgets.widget (id, title) SELECT unnest($1::uuid[]), 'Bulk'")
        .bind(e.widgets[3..].iter().map(|x| x.id).collect::<Vec<_>>())
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let report = e.check().await;
    let w = report.module("widgets").unwrap();
    assert_eq!(w.checked, 1003);
    assert_eq!(w.missing.len(), 1000);
    assert!(w.mismatched.is_empty() && w.orphaned.is_empty());
}

fn jobs_registry(e: &Env) -> Jobs {
    let sources = e.sources();
    let (spec, handler) = consistency_job(e.g.graph.clone(), move || sources.clone());
    let (rspec, rhandler) = mentions_rederive_job();
    Jobs::builder(manual_clock())
        .queue(QueueSpec::new("maintenance", 1))
        .job_kind(spec, handler)
        .job_kind(rspec, rhandler)
        .schedule(consistency_schedule())
        .build()
        .unwrap()
}

async fn enqueue(e: &Env, jobs: &Jobs, kind: &str) {
    let cx: Ctx = user_ctx("alice");
    let mut tx = wrapt_db::Tx::begin(e.g.test.db(), support::WIDGETS, &cx)
        .await
        .unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn the_consistency_job_runs_and_completes_even_with_differences() {
    let e = env().await;
    query("UPDATE fx_widgets.widget SET title = 'Renamed' WHERE id = $1")
        .bind(e.widgets[0].id)
        .execute(e.g.test.admin())
        .await
        .unwrap();
    let jobs = jobs_registry(&e);
    jobs.sync(
        e.g.test.db(),
        &Ctx::system("graph-test", manual_clock()),
        Generation(1),
    )
    .await
    .unwrap();
    enqueue(&e, &jobs, "graph.consistency").await;
    let report = drain_until_idle(&jobs, e.g.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (1, 0, 0),
        "{report:?}"
    );
    assert_eq!(report.by_kind.get("graph.consistency"), Some(&1));
}

#[tokio::test]
async fn the_mentions_rederive_placeholder_is_registered_and_completes() {
    let e = env().await;
    let jobs = jobs_registry(&e);
    let spec = jobs.kind("graph.mentions.rederive").unwrap();
    assert_eq!(spec.queue, "maintenance");
    assert!(
        jobs.schedules()
            .iter()
            .all(|s| s.kind != "graph.mentions.rederive"),
        "the placeholder has no schedule"
    );
    jobs.sync(
        e.g.test.db(),
        &Ctx::system("graph-test", manual_clock()),
        Generation(1),
    )
    .await
    .unwrap();
    enqueue(&e, &jobs, "graph.mentions.rederive").await;
    let report = drain_until_idle(&jobs, e.g.test.db(), DrainOptions::new())
        .await
        .unwrap();
    assert_eq!(
        (report.completed, report.retried, report.discarded),
        (1, 0, 0),
        "{report:?}"
    );
}

#[test]
fn the_kind_and_the_schedule_are_the_documented_ones() {
    let s = consistency_schedule();
    assert_eq!(
        (s.name, s.kind, s.cron, s.timezone),
        (
            "graph.consistency",
            "graph.consistency",
            "41 3 * * *",
            "UTC"
        )
    );
    assert_eq!(s.queue, None);
    assert_eq!(s.misfire, wrapt_jobs::Misfire::RunOnce);
    assert_eq!(s.overlap, wrapt_jobs::Overlap::Skip);
}

#[tokio::test]
async fn the_schedule_validates_in_a_registry() {
    let g = graph_db().await;
    let env = Env {
        g,
        widgets: vec![],
        gadgets: vec![],
    };
    let jobs = jobs_registry(&env);
    let schedules = jobs.schedules();
    assert_eq!(schedules.len(), 1);
    assert_eq!(schedules[0].name, "graph.consistency");
    let spec = jobs.kind("graph.consistency").unwrap();
    assert_eq!(
        (spec.queue, spec.max_attempts, spec.timeout.as_secs()),
        ("maintenance", 3, 30 * 60)
    );
}
