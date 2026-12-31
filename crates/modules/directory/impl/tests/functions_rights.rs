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

    fn works_at(&self, person: Uuid, organization: Uuid) -> Value {
        json!({"project_id": self.fx.project, "kind": "works_at", "from_id": person,
            "to_id": organization, "method": "manual", "confidence": null, "evidence": {},
            "data_class": "crm.pii", "valid_from": null})
    }

    /// The answer to `sql` with the context and `argument`, as the plugin of `pool`.
    async fn ask(&self, pool: &PgPool, sql: &str, argument: &Value) -> Value {
        sqlx::query_scalar(AssertSqlSafe(sql.to_owned()))
            .bind(self.cx(None))
            .bind(argument)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    /// What Wrapt writes down when it installs `plugin`.
    async fn declare(&self, plugin: &str, declared: &Value) -> Result<(), sqlx::Error> {
        sqlx::query("SELECT directory_api_v1._declare($1, $2)")
            .bind(plugin)
            .bind(declared)
            .execute(self.fx.test.admin())
            .await
            .map(drop)
    }

    /// Everything that is stated about records, and the sources of the people.
    async fn stated(&self) -> Value {
        sqlx::query_scalar(
            "SELECT jsonb_build_object( \
               'identifiers', (SELECT jsonb_agg(to_jsonb(i) ORDER BY i.id) FROM directory.identifier i), \
               'said', (SELECT jsonb_agg(to_jsonb(a) ORDER BY a.id) FROM directory.identifier_assertion a), \
               'relations', (SELECT jsonb_agg(to_jsonb(r) ORDER BY r.id) FROM directory.relation r), \
               'fields', (SELECT jsonb_agg(to_jsonb(x) ORDER BY x.key) FROM directory.attribute x), \
               'people', (SELECT jsonb_agg(to_jsonb(p) ORDER BY p.id) FROM directory.person p))",
        )
        .fetch_one(self.fx.test.admin())
        .await
        .unwrap()
    }

    /// Who may open the contact, as the graph keeps it.
    async fn openers(&self, id: Uuid) -> Option<Vec<String>> {
        sqlx::query_scalar("SELECT openers FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_optional(self.fx.test.admin())
            .await
            .unwrap()
            .flatten()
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

/// The kinds of another plugin, and the plugin's own ones, are not stated as an address: a value
/// there would take a customer number of Revenue, or change the one Revenue stated.
#[tokio::test]
async fn an_address_is_an_email_or_a_domain_and_nothing_else() {
    let w = world().await;
    let (person, other) = (w.person(1).await, w.person(2).await);
    let revenue = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO directory.identifier (id, project_id, kind, value_norm, match_key, entity_id) \
         VALUES ($1, $2, 'revenue.stripe_customer', 'eu:cus_1', 'kept', $3)",
    )
    .bind(revenue)
    .bind(w.fx.project)
    .bind(person)
    .execute(w.fx.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO directory.identifier_assertion (id, identifier_id, project_id, source_plugin, method) \
         VALUES (gen_random_uuid(), $1, $2, 'revenue', 'plugin')",
    )
    .bind(revenue)
    .bind(w.fx.project)
    .execute(w.fx.test.admin())
    .await
    .unwrap();
    let before = w.stated().await;
    for (kind, value, entity) in [
        ("revenue.stripe_customer", "eu:cus_1", person),
        ("revenue.stripe_customer", "eu:cus_2", other),
        ("meetings.guest", "g:1", person),
        ("phone", "1", person),
    ] {
        let mut item = w.address(entity, value);
        item["kind"] = json!(kind);
        let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
        let answer = w.ask(&w.meetings, one, &item).await;
        assert_eq!(answer["error"]["code"], "invalid", "{kind}: {answer}");
        // The CRM keeps whole records, and yet no kinds of others.
        let list = "SELECT directory_api_v1.sync_identifiers($1, ($2->0->>'entity_id')::uuid, $2->0->>'kind', $2)";
        let answer = w.ask(&w.crm, list, &json!([item])).await;
        assert_eq!(answer["error"]["code"], "invalid", "{kind}: {answer}");
        let end = "SELECT directory_api_v1.retract_identifier($1, ($2->>'project_id')::uuid, $2->>'kind', $2->>'value')";
        let answer = w.ask(&w.meetings, end, &item).await;
        assert_eq!(answer["error"]["code"], "invalid", "{kind}: {answer}");
    }
    assert_eq!(w.stated().await, before);
}

/// The data class of a statement decides who may open the contact through the plugin. One that is
/// empty, or that Wrapt does not know, would open it to people without a class.
#[tokio::test]
async fn a_statement_has_a_data_class_that_exists() {
    let w = world().await;
    let (person, other) = (w.person(1).await, w.person(2).await);
    let before = (w.stated().await, w.openers(person).await);
    for class in ["", "org", "crm.pii/x", "notes:secret", "meetings:"] {
        let mut item = w.address(person, "ada@alpha.example");
        item["data_class"] = json!(class);
        let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
        let answer = w.ask(&w.meetings, one, &item).await;
        assert_eq!(answer["error"]["code"], "invalid", "{class:?}: {answer}");
        let mut relation = w.works_at(person, other);
        relation["data_class"] = json!(class);
        let one = "SELECT directory_api_v1.assert_relation($1, $2)";
        let answer = w.ask(&w.meetings, one, &relation).await;
        assert_eq!(answer["error"]["code"], "invalid", "{class:?}: {answer}");
    }
    // The CRM states whole lists, with the same rule.
    let mut relation = w.works_at(person, other);
    relation["data_class"] = json!("");
    for sql in [
        "SELECT directory_api_v1.sync_relations($1, ($2->>'from_id')::uuid, 'works_at', jsonb_build_array($2))",
        "SELECT directory_api_v1.record_closed_relation($1, $2, now())",
    ] {
        let answer = w.ask(&w.crm, sql, &relation).await;
        assert_eq!(answer["error"]["code"], "invalid", "{answer}");
    }
    assert_eq!((w.stated().await, w.openers(person).await), before);
    let mut own = w.address(person, "ada@alpha.example");
    own["data_class"] = json!("meetings:guests");
    let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
    assert_eq!(w.ask(&w.meetings, one, &own).await, json!({"ok": "Added"}));
}

/// Nothing is said about an erased person, a merged one, a record of another project, or none.
#[tokio::test]
async fn a_statement_is_about_a_record_that_stands_in_its_project() {
    let w = world().await;
    let (person, erased, merged) = (w.person(1).await, w.person(2).await, w.person(3).await);
    sqlx::query("UPDATE directory.person SET status = 'erased', display_name = NULL WHERE id = $1")
        .bind(erased)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE directory.person SET status = 'merged', merged_into = $2 WHERE id = $1")
        .bind(merged)
        .bind(person)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let elsewhere = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'other', 'Other')")
        .bind(elsewhere)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let before = w.stated().await;
    let (address, relation) = (
        "SELECT directory_api_v1.assert_identifier($1, $2)",
        "SELECT directory_api_v1.assert_relation($1, $2)",
    );
    for about in [erased, merged, Uuid::now_v7()] {
        let answer = w
            .ask(&w.meetings, address, &w.address(about, "ada@alpha.example"))
            .await;
        assert_eq!(answer["error"]["code"], "not_found", "{answer}");
        for (from, to) in [(about, person), (person, about)] {
            let answer = w.ask(&w.meetings, relation, &w.works_at(from, to)).await;
            assert_eq!(answer["error"]["code"], "not_found", "{answer}");
        }
    }
    let mut there = w.address(person, "ada@alpha.example");
    there["project_id"] = json!(elsewhere);
    let answer = w.ask(&w.meetings, address, &there).await;
    assert_eq!(answer["error"]["code"], "not_found", "{answer}");
    assert_eq!(w.stated().await, before);
}

/// An erasure that starts while a plugin still states something waits for it and takes it along: no
/// address stays on an erased person.
#[tokio::test]
async fn an_erasure_takes_along_what_is_being_stated() {
    let w = world().await;
    let person = w.person(1).await;
    let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
    // The plugin is a source of the person already, so the statement changes no row of the person.
    let first = w.address(person, "ada@alpha.example");
    assert_eq!(
        w.ask(&w.meetings, one, &first).await,
        json!({"ok": "Added"})
    );
    let mut stating = w.meetings.begin().await.unwrap();
    sqlx::query(one)
        .bind(w.cx(None))
        .bind(w.address(person, "ada@beta.example"))
        .execute(&mut *stating)
        .await
        .unwrap();
    let crm = w.crm.clone();
    let cx = w.cx(None);
    let erasing = tokio::spawn(async move {
        sqlx::query_scalar::<_, Value>("SELECT directory_api_v1.mark_erased($1, $2)")
            .bind(cx)
            .bind(person)
            .fetch_one(&crm)
            .await
    });
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    stating.commit().await.unwrap();
    assert_eq!(erasing.await.unwrap().unwrap(), json!({"ok": null}));
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM directory.identifier")
        .fetch_one(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(left, 0);
}

/// A plugin that states an address of another plugin too adds its statement and changes nothing
/// else; one that states an address of somebody else does not learn whose it is.
#[tokio::test]
async fn an_address_of_another_plugin_stays_as_it_is() {
    let w = world().await;
    let (person, other) = (w.person(1).await, w.person(2).await);
    let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
    let first = w.address(person, "ada@alpha.example");
    assert_eq!(w.ask(&w.crm, one, &first).await, json!({"ok": "Added"}));
    let mut second = first.clone();
    second["match_key"] = json!("eve@alpha.example");
    second["is_primary"] = json!(false);
    assert_eq!(
        w.ask(&w.meetings, one, &second).await,
        json!({"ok": "Supported"})
    );
    let kept: (Option<String>, bool) =
        sqlx::query_as("SELECT match_key, is_primary FROM directory.identifier")
            .fetch_one(w.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(kept, (Some("ada@alpha.example".to_owned()), true));
    let taken = w
        .ask(&w.meetings, one, &w.address(other, "ada@alpha.example"))
        .await;
    assert_eq!(taken, json!({"ok": {"Conflict": {"owner": null}}}));
}

/// A plugin pages through the records of the Directory only for a kind that it declared and that
/// Wrapt let it compare, and gets what that comparison needs.
#[tokio::test]
async fn a_plugin_lists_no_contacts_it_was_not_let_compare() {
    let w = world().await;
    let person = w.person(1).await;
    sqlx::query("UPDATE directory.person SET visibility = 'restricted' WHERE id = $1")
        .bind(person)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    let address = w.address(person, "ada@alpha.example");
    let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
    assert_eq!(w.ask(&w.crm, one, &address).await, json!({"ok": "Added"}));
    let page =
        "SELECT directory_api_v1.identified_after($1, $2->>'kind', $2->>'entity', NULL, 100)";
    for kind in ["meetings.anything", "crm.user", "email"] {
        for entity in ["person", "organization", "account"] {
            let asked = json!({"kind": kind, "entity": entity});
            let answer = w.ask(&w.meetings, page, &asked).await;
            assert_eq!(answer["error"]["code"], "invalid", "{kind}: {answer}");
            assert!(!answer.to_string().contains("alpha.example"), "{answer}");
        }
    }
}

/// What a plugin declared counts, not what it says about it in a call.
#[tokio::test]
async fn a_plugin_adds_only_what_it_declared() {
    let w = world().await;
    let person = w.person(1).await;
    let before = w.stated().await;
    let place = "SELECT directory_api_v1.place_identifiers($1, $2->'items', $2->'kinds')";
    let placed = |class: Value| {
        json!({
            "items": [{"kind": "meetings.guest", "value": "g:1", "from": null, "to": person,
                "method": "plugin", "confidence": null, "fits": true}],
            "kinds": {"meetings.guest": {"entity": "person", "data_class": class, "refusal": "no"}},
        })
    };
    let answer = w.ask(&w.meetings, place, &placed(json!(null))).await;
    assert_eq!(answer["error"]["code"], "invalid", "{answer}");
    let write = "SELECT directory_api_v1.write_attributes($1, ($2->>'to')::uuid, $2->'values', $2->'fields')";
    let written = json!({
        "to": person,
        "values": {"meetings.role": "host"},
        "fields": {"person": {"classes": {}, "refusal": null}},
    });
    let answer = w.ask(&w.meetings, write, &written).await;
    assert_eq!(answer["error"]["code"], "invalid", "{answer}");
    assert_eq!(w.stated().await, before);
}

/// With a declaration that Wrapt accepted the plugin adds its own values and fields, for the type of
/// record and with the class of the declaration, whatever the call says.
#[tokio::test]
async fn a_declared_kind_and_field_are_written_as_declared() {
    let w = world().await;
    let person = w.person(1).await;
    w.declare("meetings", &json!([
        {"what": "identifier", "name": "meetings.guest", "entity": "person", "data_class": "meetings:guests"},
        {"what": "field", "name": "meetings.role", "entity": "person", "data_class": "crm.pii"},
        {"what": "field", "name": "meetings.size", "entity": "organization", "data_class": null},
    ]))
    .await
    .unwrap();
    let place = "SELECT directory_api_v1.place_identifiers($1, $2->'items', $2->'kinds')";
    let placed = json!({
        "items": [{"kind": "meetings.guest", "value": "g:1", "from": null, "to": person,
            "method": "plugin", "confidence": null, "fits": true}],
        "kinds": {"meetings.guest": {"entity": "organization", "data_class": null, "refusal": "no"}},
    });
    assert_eq!(w.ask(&w.meetings, place, &placed).await, json!({"ok": 1}));
    let write = "SELECT directory_api_v1.write_attributes($1, ($2->>'to')::uuid, $2->'values', $2->'fields')";
    let written = |values: Value| {
        json!({
            "to": person,
            "values": values,
            "fields": {"person": {"classes": {"meetings.role": null}, "refusal": null}},
        })
    };
    let role = written(json!({"meetings.role": "host"}));
    assert_eq!(w.ask(&w.meetings, write, &role).await, json!({"ok": true}));
    // Declared, for another type of record.
    let size = written(json!({"meetings.size": 5}));
    let answer = w.ask(&w.meetings, write, &size).await;
    assert_eq!(answer["error"]["code"], "invalid", "{answer}");
    let classes: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT (SELECT data_class FROM directory.identifier_assertion), \
                (SELECT data_class FROM directory.attribute)",
    )
    .fetch_one(w.fx.test.admin())
    .await
    .unwrap();
    assert_eq!(
        classes,
        (
            Some("meetings:guests".to_owned()),
            Some("crm.pii".to_owned())
        )
    );
}

/// The comparison gives a person's addresses, an account's key, and of an organization only what the
/// plugin placed there itself.
#[tokio::test]
async fn a_comparison_gives_what_the_declared_kind_needs() {
    let w = world().await;
    let person = w.person(1).await;
    let one = "SELECT directory_api_v1.assert_identifier($1, $2)";
    let address = w.address(person, "ada@alpha.example");
    assert_eq!(w.ask(&w.crm, one, &address).await, json!({"ok": "Added"}));
    let mut tx = w.fx.begin().await;
    let organization = w.fx.organization(9, "Alpha");
    let writer = Fx::crm();
    wrapt_directory_api::DirectoryWrites::upsert_organization(&writer, &mut tx, &organization)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut domain = w.address(organization.id, "alpha.example");
    domain["kind"] = json!("domain");
    assert_eq!(w.ask(&w.crm, one, &domain).await, json!({"ok": "Added"}));
    let account: Value = w
        .ask(
            &w.crm,
            "SELECT directory_api_v1.upsert_account($1, $2)",
            &json!({"project_id": w.fx.project, "namespace": "app", "account_id": "7", "name": "Alpha Inc"}),
        )
        .await;

    let kind = |name: &str, entity: &str, compares: bool| {
        json!({"what": "identifier", "name": name, "entity": entity, "data_class": null,
            "compares": compares})
    };
    w.declare(
        "meetings",
        &json!([
            kind("meetings.guest", "person", true),
            kind("meetings.host", "organization", true),
            kind("meetings.room", "account", true),
            kind("meetings.quiet", "person", false),
        ]),
    )
    .await
    .unwrap();
    // The type of record is the declared one, also when the call names another.
    let page = "SELECT directory_api_v1.identified_after($1, $2->>0, 'person', NULL, 100)";
    let row = |id: &Value, key: Value, emails: Value| {
        json!({"ok": [{"id": id, "project": w.fx.project, "external_key": key, "emails": emails,
            "values": []}]})
    };
    for (kind, expected) in [
        (
            "meetings.guest",
            row(&json!(person), json!(null), json!(["ada@alpha.example"])),
        ),
        (
            "meetings.host",
            row(&json!(organization.id), json!(null), json!([])),
        ),
        (
            "meetings.room",
            row(&account["ok"], json!("app:7"), json!([])),
        ),
    ] {
        let answer = w.ask(&w.meetings, page, &json!([kind])).await;
        assert_eq!(answer, expected, "{kind}");
    }
    let answer = w.ask(&w.meetings, page, &json!(["meetings.quiet"])).await;
    assert_eq!(answer["error"]["code"], "invalid", "{answer}");
    // Taken back with the plugin.
    w.declare("meetings", &json!([])).await.unwrap();
    let answer = w.ask(&w.meetings, page, &json!(["meetings.guest"])).await;
    assert_eq!(answer["error"]["code"], "invalid", "{answer}");
}

/// Wrapt writes the declarations, and refuses a name or a class that is not the plugin's.
#[tokio::test]
async fn a_plugin_declares_nothing_itself() {
    let w = world().await;
    let entry = |name: &str, class: Value| json!([{"what": "identifier", "name": name, "entity": "person", "data_class": class}]);
    let own = entry("meetings.guest", json!(null));
    w.declare("meetings", &own).await.unwrap();
    for wrong in [
        entry("crm.user", json!(null)),
        entry("meetingsx.guest", json!(null)),
        entry("meetings.guest", json!("")),
        entry("meetings.guest", json!("crm:secret")),
        json!([{"what": "source", "name": "meetings.guest", "entity": "person"}]),
        json!([{"what": "identifier", "name": "meetings.guest", "entity": "deal"}]),
    ] {
        assert_eq!(
            code(w.declare("meetings", &wrong).await),
            "23514",
            "{wrong}"
        );
    }
    let names: Vec<String> = sqlx::query_scalar("SELECT name FROM directory.declaration")
        .fetch_all(w.fx.test.admin())
        .await
        .unwrap();
    assert_eq!(names, ["meetings.guest"]);
    for pool in [&w.crm, &w.meetings, &w.notes] {
        for sql in [
            "SELECT directory_api_v1._declare('meetings', '[]')",
            "INSERT INTO directory.declaration VALUES ('meetings', 'field', 'meetings.x', 'person')",
            "UPDATE directory.declaration SET compares = true",
            "SELECT * FROM directory.declaration",
        ] {
            assert_eq!(code(sqlx::query(sql).execute(pool).await), REFUSED, "{sql}");
        }
    }
}

/// Which plugin's source made a contact says something about the person, so another plugin hears
/// only that a source did. Which ids are contacts is a question of the CRM alone.
#[tokio::test]
async fn a_plugin_learns_no_source_of_another_one() {
    let w = world().await;
    let (person, own) = (w.person(1).await, w.person(2).await);
    for (id, source) in [(person, "web-analytics.visitors"), (own, "meetings.guests")] {
        sqlx::query(
            "UPDATE directory.person SET creation_source = $2, sources = '{notes}' WHERE id = $1",
        )
        .bind(id)
        .bind(source)
        .execute(w.fx.test.admin())
        .await
        .unwrap();
    }
    let ids = "ARRAY(SELECT jsonb_array_elements_text($2)::uuid)";
    let made = format!("SELECT directory_api_v1.source_made($1, {ids})");
    let answer = w.ask(&w.meetings, &made, &json!([person, own])).await;
    let mut expected = json!({"ok": {}});
    expected["ok"][person.to_string()] = json!("");
    expected["ok"][own.to_string()] = json!("meetings.guests");
    assert_eq!(answer, expected);
    let present = format!("SELECT directory_api_v1.present_entities($1, {ids})");
    let asked = sqlx::query(AssertSqlSafe(present))
        .bind(w.cx(None))
        .bind(json!([person]))
        .execute(&w.meetings)
        .await;
    assert_eq!(code(asked), REFUSED);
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

/// The whole list of what a login may call. Whoever adds to it says what the function tells or
/// changes beyond the plugin's own facts.
#[tokio::test]
async fn the_functions_of_a_login_are_these() {
    let w = world().await;
    let of = |pool: &PgPool| {
        let pool = pool.clone();
        async move {
            sqlx::query_scalar::<_, String>(
                "SELECT p.proname::text FROM pg_proc p \
                 WHERE p.pronamespace = 'directory_api_v1'::regnamespace \
                   AND has_function_privilege(p.oid, 'EXECUTE') ORDER BY p.proname COLLATE \"C\"",
            )
            .fetch_all(&pool)
            .await
            .unwrap()
        }
    };
    let every = [
        "assert_identifier",
        "assert_relation",
        "end_source_statements",
        "forget_identifiers",
        "identified_after",
        "identifier_values_after",
        "place_identifiers",
        "purge_source",
        "retract_identifier",
        "retract_relation",
        "source_made",
        "source_on_since",
        "source_statements_after",
        "write_attributes",
    ];
    let records = [
        "backfill_needed",
        "claim_source_made",
        "copy_rules",
        "delete_domain_rule",
        "delete_match_override",
        "mark_backfill_complete",
        "mark_erased",
        "merge",
        "mirror_merge",
        "present_entities",
        "purge_entity",
        "record_closed_relation",
        "register_entity",
        "rules_copy_needed",
        "source_entities_after",
        "sync_identifiers",
        "sync_relations",
        "take_over",
        "trash_organization",
        "trash_person",
        "upsert_account",
        "upsert_domain_rule",
        "upsert_match_override",
        "upsert_organization",
        "upsert_person",
    ];
    assert_eq!(of(&w.meetings).await, every);
    let mut whole = [&every[..], &records[..]].concat();
    whole.sort_unstable();
    assert_eq!(of(&w.crm).await, whole);
    assert_eq!(of(&w.notes).await, Vec::<String>::new());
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
