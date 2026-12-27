//! PJ8c (types seed, ADR-0112): every project owns its task types, type fields and field
//! definitions. The `tasks.projects` consumer seeds a project from `projects.project.created`
//! (and, starting at the beginning of the log, the projects that exist); a project with no types is
//! also seeded on first use (ensure on miss). Needs `WRAPT_TEST_DATABASE_URL`.

use crate::support::{Fx, http::Api};
use serde_json::json;
use uuid::Uuid;
use wrapt_db::Schema;
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_projects_api::DEFAULT_PROJECT_ID;

struct W {
    fx: Fx,
    events: Events,
}

impl W {
    async fn new() -> Self {
        let mut fx = Fx::new().await;
        let late = wrapt_tasks::LateTasks::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_tasks::module_events())
            .module(ModuleEvents {
                schema: Schema::new("projects"),
                module: "projects",
                emitter: Emitter::Module,
                events: vec![
                    EventSpec::new("projects.project.created")
                        .version::<wrapt_projects_api::ProjectCreatedV1>(1),
                ],
                describer: None,
            })
            .consumer(wrapt_tasks::projects_consumer(late.clone()))
            .build()
            .unwrap();
        fx.deps.events = events.clone();
        fx.service = wrapt_tasks::service(fx.deps.clone());
        late.set(fx.deps.clone());
        Self { fx, events }
    }

    /// Writes `projects.project.created` into the outbox, as the registry would.
    async fn project_created(&self, project: Uuid, slug: &str) {
        let payload = wrapt_projects_api::ProjectCreatedV1 {
            project_id: project,
            slug: slug.to_owned(),
            currency: "USD".to_owned(),
        };
        let acl = serde_json::to_value(wrapt_events::AclSnapshot::org()).unwrap();
        let cx = wrapt_core::Ctx::system("tasks.tests", self.fx.clock.clone());
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             VALUES ($1, $2, 'projects.project.created', 1, 'projects', $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(cx.now())
        .bind(serde_json::to_value(cx.actor()).unwrap())
        .bind(format!("projects:{project}"))
        .bind(project)
        .bind(serde_json::to_value(payload).unwrap())
        .bind(acl)
        .bind(Uuid::now_v7())
        .execute(self.fx.test.admin())
        .await
        .unwrap();
    }

    async fn drain(&self) {
        let report = wrapt_testkit::events::drain(&self.events, self.fx.test.db())
            .await
            .unwrap();
        assert_eq!(report.parked.values().sum::<u32>(), 0, "{report:?}");
    }
}

/// `(types, definitions, mappings)` of a project.
async fn counts(pool: &sqlx::PgPool, project: Uuid) -> (i64, i64, i64) {
    let one = |table: &'static str| async move {
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(format!(
            "SELECT count(*) FROM tasks.{table} WHERE project_id = $1"
        )))
        .bind(project)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    (
        one("task_type").await,
        one("custom_field_def").await,
        one("type_field").await,
    )
}

async fn add_project(w: &W, slug: &str) -> Uuid {
    w.fx.add_project(slug, slug).await
}

#[tokio::test]
async fn a_new_project_is_seeded_with_its_own_copy_of_the_first_projects_catalog() {
    let w = W::new().await;
    let pool = w.fx.test.admin();
    let first = counts(pool, DEFAULT_PROJECT_ID).await;
    assert_eq!(first.0, 6, "the six migrated types");
    assert!(first.1 >= 9 && first.2 >= 9, "{first:?}");
    let halcyon = add_project(&w, "halcyon").await;
    assert_eq!(counts(pool, halcyon).await, (0, 0, 0));
    w.project_created(halcyon, "halcyon").await;
    w.drain().await;
    assert_eq!(counts(pool, halcyon).await, first);
    // the same keys and options, new definition ids; the first project is untouched
    let shared_ids: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.custom_field_def a JOIN tasks.custom_field_def b ON a.id = b.id AND a.project_id <> b.project_id",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(shared_ids, 0);
    let diverging: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM tasks.custom_field_def a JOIN tasks.custom_field_def b ON a.key = b.key AND a.entity_type = b.entity_type \
          WHERE a.project_id = $1 AND b.project_id = $2 AND (a.label, a.type, a.options, a.required, a.position) IS DISTINCT FROM (b.label, b.type, b.options, b.required, b.position)",
    )
    .bind(DEFAULT_PROJECT_ID)
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(diverging, 0);
    assert_eq!(counts(pool, DEFAULT_PROJECT_ID).await, first);
}

#[tokio::test]
async fn the_backfill_is_idempotent_resumable_and_skips_the_first_project() {
    let w = W::new().await;
    let pool = w.fx.test.admin();
    let first = counts(pool, DEFAULT_PROJECT_ID).await;
    let (a, b) = (
        add_project(&w, "alpha").await,
        add_project(&w, "beta").await,
    );
    // the first project's own creation event (an upgraded installation has one): a no-op
    w.project_created(DEFAULT_PROJECT_ID, "default").await;
    w.project_created(a, "alpha").await;
    w.drain().await;
    assert_eq!(counts(pool, a).await, first);
    assert_eq!(counts(pool, b).await, (0, 0, 0), "no event for beta yet");
    assert_eq!(counts(pool, DEFAULT_PROJECT_ID).await, first);
    // an administrator customises alpha's catalog
    sqlx::query(
        "UPDATE tasks.task_type SET label = 'Alpha dev' WHERE key = 'dev' AND project_id = $1",
    )
    .bind(a)
    .execute(pool)
    .await
    .unwrap();
    // resume: the consumer continues from its position and seeds beta; a replayed event and a
    // second run change nothing, and alpha's edit is not overwritten
    w.project_created(b, "beta").await;
    w.project_created(a, "alpha").await;
    w.drain().await;
    w.drain().await;
    assert_eq!(counts(pool, b).await, first);
    assert_eq!(counts(pool, a).await, first);
    let label: String = sqlx::query_scalar(
        "SELECT label FROM tasks.task_type WHERE key = 'dev' AND project_id = $1",
    )
    .bind(a)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(label, "Alpha dev");
}

#[tokio::test]
async fn a_project_with_no_types_is_seeded_on_first_use_and_one_with_types_is_not_reseeded() {
    let api = Api::new().await;
    let pool = api.fx.test.admin();
    let first = counts(pool, DEFAULT_PROJECT_ID).await;
    assert_eq!(counts(pool, api.alpha).await, (0, 0, 0));
    // the first task of the project seeds it, with no creation event
    let r = api
        .create(
            "tok-pa",
            json!({"title": "First", "project": "alpha", "type": "dev"}),
        )
        .await;
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(counts(pool, api.alpha).await, first);
    // an administrator removes a type from alpha; it is not brought back
    sqlx::query("DELETE FROM tasks.type_field WHERE type_key = 'mkt' AND project_id = $1")
        .bind(api.alpha)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM tasks.task_type WHERE key = 'mkt' AND project_id = $1")
        .bind(api.alpha)
        .execute(pool)
        .await
        .unwrap();
    let r = api
        .create(
            "tok-pa",
            json!({"title": "Gone", "project": "alpha", "type": "mkt"}),
        )
        .await;
    assert_eq!(r.status, 422, "{}", r.body);
    let (types, _, _) = counts(pool, api.alpha).await;
    assert_eq!(types, first.0 - 1);
    // beta, never used, still has nothing: another project's use does not seed it
    assert_eq!(counts(pool, api.beta).await, (0, 0, 0));
}

#[tokio::test]
async fn concurrent_first_uses_seed_a_project_once() {
    let api = Api::new().await;
    let pool = api.fx.test.admin();
    let first = counts(pool, DEFAULT_PROJECT_ID).await;
    let reads = [
        api.call(
            "tok-pa",
            "GET",
            "/api/v1/tasks/types",
            "/api/v1/tasks/types?project=alpha",
            &[],
            None,
        ),
        api.call(
            "tok-pab",
            "GET",
            "/api/v1/tasks/types",
            "/api/v1/tasks/types?project=alpha",
            &[],
            None,
        ),
        api.call(
            "tok-pa",
            "GET",
            "/api/v1/tasks/types",
            "/api/v1/tasks/types?project=alpha",
            &[],
            None,
        ),
    ];
    for r in futures_util::future::join_all(reads).await {
        assert_eq!(r.status, 200, "{}", r.body);
    }
    assert_eq!(counts(pool, api.alpha).await, first);
}

/// A new project takes the project-independent defaults, nothing
/// from another project: the first project's later edits stay in the first project.
#[tokio::test]
async fn a_new_project_gets_the_defaults_not_the_first_projects_edits() {
    let w = W::new().await;
    let pool = w.fx.test.admin();
    sqlx::query("UPDATE tasks.task_type SET label = 'Renamed', archived_at = now() WHERE key = 'dev' AND project_id = $1")
        .bind(DEFAULT_PROJECT_ID).execute(pool).await.unwrap();
    sqlx::query("UPDATE tasks.custom_field_def SET label = 'Edited kind' WHERE key = 'kind' AND project_id = $1")
        .bind(DEFAULT_PROJECT_ID).execute(pool).await.unwrap();
    let halcyon = add_project(&w, "halcyon").await;
    w.project_created(halcyon, "halcyon").await;
    w.drain().await;
    let (label, archived): (String, bool) = sqlx::query_as(
        "SELECT label, archived_at IS NOT NULL FROM tasks.task_type WHERE key = 'dev' AND project_id = $1",
    )
    .bind(halcyon).fetch_one(pool).await.unwrap();
    assert_eq!((label.as_str(), archived), ("Development", false));
    let kind: String = sqlx::query_scalar(
        "SELECT label FROM tasks.custom_field_def WHERE key = 'kind' AND project_id = $1",
    )
    .bind(halcyon)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(kind, "Kind");
}

/// A project that holds tasks and has no creation event is seeded by
/// the backfill from Tasks' own rows, without any first use, and the unseeded count reaches zero.
#[tokio::test]
async fn the_backfill_seeds_a_project_with_tasks_and_no_event_and_counts_none_left() {
    let w = W::new().await;
    let pool = w.fx.test.admin();
    let halcyon = add_project(&w, "halcyon").await;
    // A task whose project holds no type is a tail the foreign key (PJ8c types fk) now refuses;
    // the backfill still repairs one that a database carries from before it.
    sqlx::query("ALTER TABLE tasks.task DROP CONSTRAINT task_type_key_project_fk")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tasks.task (id,number,created_by,updated_by,created_via,updated_via,type_key,title,rank,origin_channel,platform_project_id) VALUES ($1,1,$2,$2,'{}','{}','dev','Fictional','a0','api',$3)")
        .bind(Uuid::now_v7()).bind(crate::support::user(1)).bind(halcyon).execute(pool).await.unwrap();
    let job = wrapt_tasks::TasksProjectBackfill::new(w.fx.test.db().clone(), w.fx.graph.clone());
    let cx = wrapt_core::Ctx::system("tasks.tests", w.fx.clock.clone());
    assert_eq!(job.count_unseeded(&cx).await.unwrap(), 1);
    assert_eq!(
        counts(pool, halcyon).await,
        (0, 0, 0),
        "no lazy seeding happened"
    );
    job.backfill(&cx, || false).await.unwrap();
    assert_eq!(job.count_unseeded(&cx).await.unwrap(), 0);
    let first = counts(pool, DEFAULT_PROJECT_ID).await;
    assert_eq!(counts(pool, halcyon).await, first);
    // a second run changes nothing
    job.backfill(&cx, || false).await.unwrap();
    assert_eq!(counts(pool, halcyon).await, first);
}

/// A create that misses the type while another transaction seeds the
/// project must wait for it and then find the type, not report "unknown type". The seeding
/// transaction is held open (it owns the project's catalog lock and has written `dev`); the create
/// reaches the lock and waits there; then the seed commits.
#[tokio::test]
async fn a_create_racing_the_seed_waits_for_it_and_finds_the_type() {
    let api = Api::new().await;
    let pool = api.fx.test.admin();
    let mut seeding = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('tasks.catalog:' || $1::text, 0))")
        .bind(api.alpha)
        .execute(&mut *seeding)
        .await
        .unwrap();
    sqlx::query("INSERT INTO tasks.task_type (key,label,color,icon,position,template_md,project_id) VALUES ('dev','Development','#5E6AD2','code',0,'SEEDED',$1)")
        .bind(api.alpha)
        .execute(&mut *seeding)
        .await
        .unwrap();
    let create = api.create(
        "tok-pa",
        json!({"title": "Racing", "project": "alpha", "type": "dev"}),
    );
    let release = async {
        // the create has missed the type and waits for the catalog lock
        for _ in 0..200 {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted",
            )
            .fetch_one(pool)
            .await
            .unwrap();
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        seeding.commit().await.unwrap();
    };
    let (r, ()) = tokio::join!(create, release);
    assert_eq!(r.status, 201, "{}", r.body);
    assert_eq!(r.body["description_md"], "SEEDED");
}
