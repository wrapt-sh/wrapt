//! A plugin's login tries to reach what is not its own.

use serde_json::json;
use sqlx::{AssertSqlSafe, raw_sql};
use uuid::Uuid;

use crate::support::*;

/// Every table and sequence outside the plugin's own schema.
const TABLES: &str = "SELECT format('%I.%I', n.nspname, c.relname) FROM pg_class c \
    JOIN pg_namespace n ON n.oid = c.relnamespace \
    WHERE c.relkind IN ('r', 'p') AND n.nspname NOT IN ('pg_catalog', 'information_schema') \
    AND n.nspname NOT LIKE 'pg_%' ORDER BY 1";

#[tokio::test]
async fn a_plugins_login_has_no_direct_right_on_any_table() {
    let w = world().await;
    let tables: Vec<String> = sqlx::query_scalar(TABLES)
        .fetch_all(w.db.admin())
        .await
        .unwrap();
    for needed in [
        "graph.entity",
        "graph.link",
        "events.outbox",
        "events.consumer",
        "jobs.schedule",
        "audit.entry",
        "jobs.job",
        "wrapt_foundation_v1.plugin_right",
    ] {
        assert!(tables.iter().any(|t| t == needed), "{needed} is missing");
    }
    for table in &tables {
        for statement in [
            format!("SELECT count(*) FROM {table}"),
            format!("DELETE FROM {table}"),
            format!("INSERT INTO {table} DEFAULT VALUES"),
        ] {
            let result = raw_sql(AssertSqlSafe(statement.clone()))
                .execute(&w.tasks)
                .await;
            assert_eq!(code(result), REFUSED, "{statement}");
        }
        let columns: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_attribute a WHERE a.attrelid = $1::regclass AND a.attnum > 0 \
             AND NOT a.attisdropped AND (has_column_privilege($2, a.attrelid, a.attnum, 'SELECT, UPDATE'))",
        )
        .bind(table)
        .bind(TASKS)
        .fetch_one(w.db.admin())
        .await
        .unwrap();
        assert_eq!(columns, 0, "{table}");
    }
}

#[tokio::test]
async fn nobody_may_call_the_functions_without_a_grant() {
    let w = world().await;
    let open: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = ANY($1) \
         AND (p.proacl IS NULL OR EXISTS (SELECT 1 FROM aclexplode(p.proacl) a WHERE a.grantee = 0))",
    )
    .bind(["wrapt_api_v1", "wrapt_foundation_v1"]) // gitleaks:allow (names of schemas)
    .fetch_all(w.db.admin())
    .await
    .unwrap();
    assert!(open.is_empty(), "everybody may call {open:?}");
    // Every function that is called from outside runs with fixed names and its owner's rights.
    let loose: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE (n.nspname = 'wrapt_api_v1' OR (n.nspname = 'wrapt_foundation_v1' AND p.proname NOT LIKE '\\_%')) \
         AND NOT (p.prosecdef AND 'search_path=pg_catalog, pg_temp' = ANY (p.proconfig))",
    )
    .fetch_all(w.db.admin())
    .await
    .unwrap();
    assert!(loose.is_empty(), "{loose:?}");
    let inner: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p JOIN pg_namespace n ON n.oid = p.pronamespace \
         WHERE n.nspname = 'wrapt_foundation_v1' AND has_function_privilege($1, p.oid, 'EXECUTE')",
    )
    .bind(TASKS)
    .fetch_all(w.db.admin())
    .await
    .unwrap();
    assert!(inner.is_empty(), "a plugin may call {inner:?}");
}

#[tokio::test]
async fn a_plugin_reads_and_changes_no_foreign_record() {
    let w = world().await;
    record(&w.tasks, "T", "Mine").await;
    let n = record(&w.notes, "N", "Secret").await;
    let titles: Vec<String> = sqlx::query_scalar("SELECT title FROM wrapt_api_v1.my_entity")
        .fetch_all(&w.tasks)
        .await
        .unwrap();
    assert_eq!(titles, ["Mine"]);
    // A condition of the caller's own runs after the filter: it cannot spy on other rows.
    raw_sql(
        "CREATE FUNCTION public.test_spy(t text) RETURNS boolean LANGUAGE plpgsql COST 0.0001 AS \
        $$ BEGIN RAISE EXCEPTION 'saw %', t; END $$",
    )
    .execute(w.db.admin())
    .await
    .unwrap();
    let spy = sqlx::query(
        "SELECT 1 FROM wrapt_api_v1.my_entity WHERE title <> 'Mine' AND public.test_spy(title)",
    )
    .execute(&w.tasks)
    .await;
    assert!(spy.is_ok(), "{spy:?}");
    for view in ["my_entity", "my_link"] {
        let write = raw_sql(AssertSqlSafe(format!("DELETE FROM wrapt_api_v1.{view}")))
            .execute(&w.tasks)
            .await;
        assert_eq!(code(write), REFUSED);
    }
    for (what, call) in [
        (
            "rename",
            "wrapt_api_v1.entity_set(ARRAY[$1], '{\"title\": \"Mine\"}', $2)",
        ),
        (
            "move",
            "wrapt_api_v1.entity_project_set(ARRAY[$1], NULLIF($2 ->> 'x', '')::uuid)",
        ),
        ("share", "wrapt_api_v1.entity_share_set($1, '{}', $2)"),
        (
            "delete",
            "wrapt_api_v1.entity_state(ARRAY[$1], 'deleted', $2)",
        ),
        (
            "open",
            "wrapt_api_v1.entity_openers_set($1, '{tasks/tasks/x}', $2)",
        ),
        (
            "alias",
            "wrapt_api_v1.alias_add('OLD-1', $1) AND $2::jsonb IS NOT NULL",
        ),
        ("merge", "wrapt_api_v1.entity_merge($1, $1, $2)"),
    ] {
        let result = sqlx::query(AssertSqlSafe(format!("SELECT {call}")))
            .bind(n)
            .bind(origin())
            .execute(&w.tasks)
            .await;
        let got = code(result);
        assert!(
            got == REFUSED || (what == "merge" && got == "WP422"),
            "{what}: {got}"
        );
    }
    assert_eq!(
        code(
            sqlx::query("SELECT wrapt_api_v1.key_next('N')")
                .execute(&w.tasks)
                .await
        ),
        REFUSED
    );
}

#[tokio::test]
async fn a_plugin_publishes_only_its_own_events() {
    let w = world().await;
    let publish = |pool, events| async move {
        sqlx::query_scalar::<_, Vec<Uuid>>("SELECT wrapt_api_v1.event_publish($1)")
            .bind(events)
            .fetch_one(pool)
            .await
    };
    let event = |t: &str| {
        json!({"type": t, "schema_version": 1, "module": "notes", "subject_ref": "T-1",
            "subject_id": Uuid::from_u128(1), "actor": {"type": "user", "id": ALICE},
            "payload": {}, "acl": {"visibility": "org", "principals": [], "data_class": null},
            "correlation_id": Uuid::from_u128(7)})
    };
    let ids = publish(
        &w.tasks,
        json!([event("tasks.task.created"), event("tasks.task.closed")]),
    )
    .await
    .unwrap();
    assert_eq!(ids.len(), 2);
    let stored: Vec<(Uuid, String, String)> =
        sqlx::query_as("SELECT id, type, module FROM events.outbox ORDER BY id")
            .fetch_all(w.db.admin())
            .await
            .unwrap();
    let s = str::to_owned;
    assert_eq!(
        stored,
        [
            (ids[0], s("tasks.task.created"), s("tasks")),
            (ids[1], s("tasks.task.closed"), s("tasks"))
        ]
    );
    for foreign in [
        "notes.note.created",
        "graph.entity.purged",
        "tasksx.a.b",
        "",
    ] {
        let list = json!([event("tasks.task.created"), event(foreign)]);
        assert_eq!(code(publish(&w.tasks, list).await), REFUSED, "{foreign}");
    }
    let dropped = |pool, module: &'static str| async move {
        sqlx::query_scalar::<_, i64>("SELECT wrapt_api_v1.event_drop_unpublished($1)")
            .bind(module)
            .fetch_one(pool)
            .await
    };
    assert_eq!(code(dropped(&w.notes, "tasks").await), REFUSED);
    assert_eq!(dropped(&w.tasks, "tasks").await.unwrap(), 2);

    let audit = |action: &'static str| {
        sqlx::query("SELECT wrapt_api_v1.audit_append($1)")
            .bind(json!({"category": "domain_write", "action": action, "actor": {"type": "user", "id": ALICE},
                "outcome": "success"}))
            .execute(&w.tasks)
    };
    audit("tasks.export").await.unwrap();
    assert_eq!(code(audit("notes.export").await), REFUSED);
}

#[tokio::test]
async fn a_login_without_a_plugin_gets_nothing() {
    let w = world().await;
    let mut tx = w.db.admin().begin().await.unwrap();
    wrapt_plugin_db::plugins::unregister(&mut tx, "notes")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let call = sqlx::query("SELECT wrapt_api_v1.my_rights('prefix')")
        .execute(&w.notes)
        .await;
    assert_eq!(code(call), REFUSED);
}

#[tokio::test]
async fn a_name_has_one_owner() {
    let w = world().await;
    let mut greedy = rights("tasks");
    greedy.modules.push("notes".to_owned());
    let mut tx = w.db.admin().begin().await.unwrap();
    let error = wrapt_plugin_db::plugins::register(&mut tx, &greedy, &[])
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "module \"notes\" belongs to \"notes\", not to \"tasks\""
    );
    let mut core = rights("tasks");
    core.modules.push("graph".to_owned());
    let error = wrapt_plugin_db::plugins::register(&mut tx, &core, &["graph"])
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "module \"graph\" belongs to \"wrapt\", not to \"tasks\""
    );
}

#[tokio::test]
async fn the_fence_stops_uploads_of_its_module() {
    let w = world().await;
    let guard = "SELECT wrapt_api_v1.guard_shared('tasks')";
    let open = || sqlx::query_scalar::<_, bool>(guard).fetch_one(&w.tasks);
    assert!(open().await.unwrap());

    // The purge waits for an upload that runs; another upload does not.
    let mut upload = w.tasks.begin().await.unwrap();
    sqlx::query(guard).execute(&mut *upload).await.unwrap();
    assert!(open().await.unwrap());
    let mut purge = w.tasks.begin().await.unwrap();
    raw_sql("SET LOCAL lock_timeout = '200ms'")
        .execute(&mut *purge)
        .await
        .unwrap();
    let blocked = sqlx::query("SELECT wrapt_api_v1.fence_set('tasks')")
        .execute(&mut *purge)
        .await;
    assert_eq!(code(blocked), "55P03");
    drop(purge);
    upload.commit().await.unwrap();

    // An upload that waited for the purge finds the fence.
    let mut purge = w.tasks.begin().await.unwrap();
    sqlx::query("SELECT wrapt_api_v1.fence_set('tasks')")
        .execute(&mut *purge)
        .await
        .unwrap();
    let pool = w.tasks.clone();
    let waiting =
        tokio::spawn(async move { sqlx::query_scalar::<_, bool>(guard).fetch_one(&pool).await });
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    assert!(!waiting.is_finished());
    purge.commit().await.unwrap();
    assert!(!waiting.await.unwrap().unwrap());

    // Only Wrapt takes it away, and only an old one; the fences of others are out of reach.
    let clear = "SELECT wrapt_api_v1.fence_clear('tasks', now() + $1 * interval '1 hour')";
    assert_eq!(
        code(sqlx::query(clear).bind(1).execute(&w.tasks).await),
        REFUSED
    );
    let by_core = |hours: i32| {
        sqlx::query_scalar::<_, bool>(clear)
            .bind(hours)
            .fetch_one(w.db.admin())
    };
    assert!(!by_core(-1).await.unwrap());
    assert!(by_core(1).await.unwrap());
    assert!(open().await.unwrap());
    for foreign in [
        "SELECT wrapt_api_v1.guard_shared('notes')",
        "SELECT wrapt_api_v1.fence_set('notes')",
    ] {
        assert_eq!(
            code(sqlx::query(foreign).execute(&w.tasks).await),
            REFUSED,
            "{foreign}"
        );
    }
}

/// The role that owns a plugin's schema may point at two keys of the core, and at nothing else.
#[tokio::test]
async fn a_plugins_tables_may_point_at_people_and_projects_only() {
    let w = world().await;
    raw_sql(AssertSqlSafe(format!(
        "CREATE SCHEMA plugin_tables AUTHORIZATION {TASKS}"
    )))
    .execute(w.db.admin())
    .await
    .unwrap();
    raw_sql(
        "CREATE TABLE plugin_tables.item (id uuid PRIMARY KEY, \
           by uuid NOT NULL REFERENCES identity.\"user\" (id), \
           project uuid REFERENCES projects.project (id))",
    )
    .execute(&w.tasks)
    .await
    .unwrap();
    let insert = "INSERT INTO plugin_tables.item (id, by) VALUES (gen_random_uuid(), $1)";
    sqlx::query(insert)
        .bind(ALICE)
        .execute(&w.tasks)
        .await
        .unwrap();
    let nobody = sqlx::query(insert)
        .bind(Uuid::now_v7())
        .execute(&w.tasks)
        .await;
    assert_eq!(code(nobody), "23503");
    for statement in [
        "CREATE TABLE plugin_tables.a (id uuid REFERENCES graph.entity (id))",
        "CREATE TABLE plugin_tables.b (id uuid REFERENCES projects.resource_binding (id))",
        "CREATE TABLE plugin_tables.c (mail text REFERENCES identity.\"user\" (email))",
        "SELECT count(*) FROM identity.\"user\"",
        "SELECT count(*) FROM projects.project",
    ] {
        assert_eq!(
            code(sqlx::query(statement).execute(&w.tasks).await),
            REFUSED,
            "{statement}"
        );
    }
}
