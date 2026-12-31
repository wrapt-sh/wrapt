//! A plugin that runs as its own program reaches the Directory only through `directory_api_v1`,
//! with a login that has no other right on it, and only in its own name.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod support;

use serde_json::{Value, json};
use sqlx::postgres::PgPoolOptions;
use sqlx::{AssertSqlSafe, PgPool, raw_sql};
use support::Fx;
use uuid::Uuid;
use wrapt_core::refs::Prefix;
use wrapt_plugin_db::plugins::{KeyPrefix, PluginRights, grant_roles, register};

const CRM: &str = "wrapt_test_directory_crm";
const MEETINGS: &str = "wrapt_test_directory_meetings";
const NOTES: &str = "wrapt_test_directory_notes";
const REFUSED: &str = "42501";

/// Three installed plugins: `crm` keeps records in the Directory, `meetings` states facts, and
/// `notes` does not require the Directory.
struct World {
    fx: Fx,
    crm: PgPool,
    meetings: PgPool,
    notes: PgPool,
}

/// Connections whose `session_user` is the plugin's login, as with a password of its own.
fn login(fx: &Fx, role: &'static str) -> PgPool {
    PgPoolOptions::new()
        .max_connections(2)
        .after_connect(move |conn, _| {
            Box::pin(async move {
                raw_sql(AssertSqlSafe(format!("SET SESSION AUTHORIZATION {role}")))
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with((*fx.test.admin().connect_options()).clone())
}

async fn world() -> World {
    let fx = Fx::new().await;
    let graph = wrapt_graph::Graph::new(
        wrapt_graph::GraphRegistry::builder()
            .module(wrapt_directory::module_graph())
            .build()
            .unwrap(),
    );
    graph.sync_registry(fx.test.db(), &fx.cx).await.unwrap();
    for (id, role, prefix) in [
        ("crm", CRM, "D"),
        ("meetings", MEETINGS, "M"),
        ("notes", NOTES, "N"),
    ] {
        let mut tx = fx.test.admin().begin().await.unwrap();
        raw_sql(AssertSqlSafe(format!(
            "DO $$ BEGIN CREATE ROLE {role} NOLOGIN; \
             EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$"
        )))
        .execute(&mut *tx)
        .await
        .unwrap();
        grant_roles(&mut tx, role, role).await.unwrap();
        let rights = PluginRights {
            id: id.to_owned(),
            login: Some(role.to_owned()),
            modules: vec![id.to_owned()],
            prefixes: vec![KeyPrefix {
                prefix: Prefix::new(prefix),
                module: id.to_owned(),
                entity_type: "record".to_owned(),
                children: vec![],
                autodetect: false,
            }],
            ..PluginRights::default()
        };
        register(&mut tx, &rights, &["graph", "identity"])
            .await
            .unwrap();
        if id != "notes" {
            sqlx::query("SELECT directory_api_v1._admit($1, $2)")
                .bind(role)
                .bind(id == "crm")
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        tx.commit().await.unwrap();
    }
    let (crm, meetings, notes) = (login(&fx, CRM), login(&fx, MEETINGS), login(&fx, NOTES));
    World {
        fx,
        crm,
        meetings,
        notes,
    }
}

fn code<T: std::fmt::Debug>(result: Result<T, sqlx::Error>) -> String {
    let error = result.expect_err("the statement must fail");
    error
        .as_database_error()
        .unwrap_or_else(|| panic!("not a database error: {error}"))
        .code()
        .unwrap()
        .into_owned()
}

impl World {
    /// The first argument of every function, in the name of `plugin`.
    fn cx(&self, plugin: Option<&str>) -> Value {
        json!({
            "plugin": plugin,
            "actor": {"type": "user", "id": self.fx.user},
            "actor_id": self.fx.user,
            "correlation_id": Uuid::from_u128(7),
            "emit": true,
            "graph": true,
        })
    }

    fn entity(&self, id: Uuid) -> Value {
        json!({"id": id, "kind": "person", "title": "Ada Example", "chip_state": "active",
            "project_id": self.fx.project, "visibility": "org", "acl_principals": [],
            "data_class": null})
    }

    fn address(&self, person: Uuid, value: &str) -> Value {
        json!({"project_id": self.fx.project, "entity_id": person, "kind": "email", "value": value,
            "match_key": value, "is_primary": true, "method": "manual", "confidence": null,
            "evidence": {}, "data_class": "crm.pii"})
    }

    async fn person(&self, number: i64) -> Uuid {
        let person = self.fx.person(number, "Ada Example");
        let mut tx = self.fx.begin().await;
        let writer = Fx::crm();
        wrapt_directory_api::DirectoryWrites::upsert_person(&writer, &mut tx, &person)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        person.id
    }
}

/// The CRM as a program of its own creates a person, in one transaction with its own work.
#[tokio::test]
async fn a_plugin_writes_a_record_in_its_own_transaction() {
    let w = world().await;
    for committed in [false, true] {
        let id = Uuid::now_v7();
        let mut tx = w.crm.begin().await.unwrap();
        let number: Value = sqlx::query_scalar("SELECT directory_api_v1.register_entity($1, $2)")
            .bind(w.cx(None))
            .bind(w.entity(id))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let mut row = serde_json::to_value(w.fx.person(0, "Ada Example")).unwrap();
        row["id"] = json!(id);
        row["number"] = number["ok"].clone();
        for (sql, argument) in [
            ("SELECT directory_api_v1.upsert_person($1, $2)", row),
            (
                "SELECT directory_api_v1.assert_identifier($1, $2)",
                w.address(id, "ada@alpha.example"),
            ),
        ] {
            let answer: Value = sqlx::query_scalar(sql)
                .bind(w.cx(None))
                .bind(argument)
                .fetch_one(&mut *tx)
                .await
                .unwrap();
            assert!(answer.get("ok").is_some(), "{answer}");
        }
        if committed {
            tx.commit().await.unwrap();
        } else {
            tx.rollback().await.unwrap();
        }
        let left = i64::from(committed);
        for table in ["directory.person", "directory.identifier", "graph.entity"] {
            let sql = format!("SELECT count(*) FROM {table}");
            assert_eq!(w.fx.count(&sql).await, left, "{table}");
        }
        let events = "SELECT count(*) FROM events.outbox WHERE type LIKE 'directory.%'";
        assert_eq!(w.fx.count(events).await, 2 * left);
    }
    // It stands under the name of the login, which the call did not say.
    let own = "SELECT count(*) FROM directory.identifier_assertion WHERE source_plugin = 'crm'";
    assert_eq!(w.fx.count(own).await, 1);
}

/// A plugin that keeps no records in the Directory states facts, and nothing more.
#[tokio::test]
async fn a_plugin_calls_only_what_it_was_admitted_to() {
    let w = world().await;
    let person = w.person(1).await;
    let stated: Value = sqlx::query_scalar("SELECT directory_api_v1.assert_identifier($1, $2)")
        .bind(w.cx(None))
        .bind(w.address(person, "ada@alpha.example"))
        .fetch_one(&w.meetings)
        .await
        .unwrap();
    assert_eq!(stated, json!({"ok": "Added"}));
    // Every plugin asks which records only a creation source made (Revenue, before it creates one).
    let made: Value = sqlx::query_scalar("SELECT directory_api_v1.source_made($1, $2)")
        .bind(w.cx(None))
        .bind(vec![person])
        .fetch_one(&w.meetings)
        .await
        .unwrap();
    assert_eq!(made, json!({"ok": {}}));

    let merge = json!({"kind": "person", "loser": person, "survivor": person,
        "merge_record": Uuid::now_v7(), "choices": {}});
    let calls = [
        (
            "SELECT directory_api_v1.register_entity($1, $2)",
            w.entity(Uuid::now_v7()),
        ),
        ("SELECT directory_api_v1.merge($1, $2)", merge),
        ("SELECT directory_api_v1.create_record($1, $2)", json!({})),
        (
            "SELECT directory_api_v1.purge_entity($1, ($2::jsonb->>0)::uuid)",
            json!([person]),
        ),
        (
            "SELECT directory_api_v1.purge_person($1, ($2::jsonb->>0)::uuid)",
            json!([person]),
        ),
        (
            "SELECT directory_api_v1.unmerge($1, ($2::jsonb->>0)::uuid)",
            json!([person]),
        ),
        (
            "SELECT directory_api_v1.erase_people($1, ARRAY[($2::jsonb->>0)::uuid])",
            json!([person]),
        ),
        ("SELECT directory_api_v1._begin($1), $2::jsonb", json!(null)),
    ];
    for (sql, argument) in calls {
        for (pool, may) in [
            (&w.meetings, false),
            (&w.notes, false),
            (
                &w.crm,
                sql.contains(".merge(") || sql.contains("register") || sql.contains("purge_entity"),
            ),
        ] {
            let done = sqlx::query(sql)
                .bind(w.cx(None))
                .bind(&argument)
                .execute(pool)
                .await;
            if may {
                done.unwrap();
            } else {
                assert_eq!(code(done), REFUSED, "{sql}");
            }
        }
    }
    // Who may call what is not for a plugin to decide.
    let admit = sqlx::query("SELECT directory_api_v1._admit($1, true)")
        .bind(MEETINGS)
        .execute(&w.meetings)
        .await;
    assert_eq!(code(admit), REFUSED);
    let not_required = sqlx::query("SELECT directory_api_v1.assert_identifier($1, $2)")
        .bind(w.cx(None))
        .bind(w.address(person, "other@alpha.example"))
        .execute(&w.notes)
        .await;
    assert_eq!(code(not_required), REFUSED);
}

#[tokio::test]
async fn a_plugin_reads_and_changes_no_table_itself() {
    let w = world().await;
    let person = w.person(1).await;
    for sql in [
        "SELECT * FROM directory.person",
        "SELECT * FROM directory.identifier_assertion",
        "UPDATE directory.person SET display_name = 'Eve'",
        "DELETE FROM directory.identifier",
        "INSERT INTO directory.domain_rule (pattern, kind, source) VALUES ('a.example', 'ignored', 'manual')",
        "SELECT * FROM graph.entity",
        "UPDATE graph.entity SET openers = '{}'",
        "SELECT * FROM events.outbox",
        "SELECT * FROM wrapt_foundation_v1.source_resolve('directory', '{}', 'none')",
    ] {
        for pool in [&w.crm, &w.meetings, &w.notes] {
            assert_eq!(code(sqlx::query(sql).execute(pool).await), REFUSED, "{sql}");
        }
    }
    let name: String =
        sqlx::query_scalar("SELECT display_name FROM directory.person WHERE id = $1")
            .bind(person)
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(name, "Ada Example");
}

/// What another plugin states is safe from a plugin that uses its name, or its kinds and fields.
#[tokio::test]
async fn a_plugin_speaks_only_for_itself() {
    let w = world().await;
    let person = w.person(1).await;
    for (sql, argument) in [
        (
            "SELECT directory_api_v1.assert_identifier($1, $2)",
            w.address(person, "ada@alpha.example"),
        ),
        (
            "SELECT directory_api_v1.purge_source($1), $2::jsonb",
            json!(null),
        ),
    ] {
        for other in ["crm", "directory", "notes"] {
            let done = sqlx::query(sql)
                .bind(w.cx(Some(other)))
                .bind(&argument)
                .execute(&w.meetings)
                .await;
            assert_eq!(code(done), REFUSED, "{sql}");
        }
    }
    let foreign: Value =
        sqlx::query_scalar("SELECT directory_api_v1.place_identifiers($1, $2, $3)")
            .bind(w.cx(None))
            .bind(
                json!([{"kind": "crm.user", "value": "a:1", "from": null, "to": person,
                "method": "plugin", "confidence": null, "fits": true}]),
            )
            .bind(json!({"crm.user": {"entity": "person", "data_class": null, "refusal": "no"}}))
            .fetch_one(&w.meetings)
            .await
            .unwrap();
    assert_eq!(foreign["error"]["code"], "invalid", "{foreign}");
    let field: Value =
        sqlx::query_scalar("SELECT directory_api_v1.write_attributes($1, $2, $3, $4)")
            .bind(w.cx(None))
            .bind(person)
            .bind(json!({"crm.score": 5}))
            .bind(json!({"person": {"classes": {}, "refusal": null}}))
            .fetch_one(&w.meetings)
            .await
            .unwrap();
    assert_eq!(field["error"]["code"], "invalid", "{field}");
    assert_eq!(w.fx.sources("person", person).await, ["crm"]);
}

/// The events and the openers of a write are not the plugin's to leave out or to add to.
#[tokio::test]
async fn a_plugin_cannot_silence_or_forge_events() {
    let w = world().await;
    let person = w.person(1).await;
    let mut cx = w.cx(None);
    cx["emit"] = json!(false);
    cx["graph"] = json!(false);
    let forged = json!({"type": "directory.person.erased", "id": person, "ref": "P-1",
        "version": 1, "acl": {}, "contacts": [], "payload": {}});
    let mut tx = w.meetings.begin().await.unwrap();
    sqlx::query("SELECT set_config('directory_api.out', $1, true)")
        .bind(forged.to_string())
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("SELECT directory_api_v1.assert_identifier($1, $2)")
        .bind(cx)
        .bind(w.address(person, "ada@alpha.example"))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let types: Vec<String> =
        sqlx::query_scalar("SELECT type FROM events.outbox WHERE type LIKE 'directory.%'")
            .fetch_all(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(types, ["directory.identifier.asserted"]);
}

/// Nobody has a right by default, and what a plugin can call runs with a fixed search path.
#[tokio::test]
async fn every_function_is_closed_by_default() {
    let w = world().await;
    let open: Vec<String> = sqlx::query_scalar(
        "SELECT p.oid::regprocedure::text FROM pg_proc p \
         WHERE p.pronamespace = 'directory_api_v1'::regnamespace AND ( \
           p.proacl IS NULL \
           OR EXISTS (SELECT 1 FROM aclexplode(p.proacl) a WHERE a.grantee = 0) \
           OR p.prosecdef <> (p.proname NOT LIKE '\\_%') \
           OR (p.prosecdef AND NOT 'search_path=pg_catalog, pg_temp' = ANY(p.proconfig)))",
    )
    .fetch_all(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(open, Vec::<String>::new());
}
