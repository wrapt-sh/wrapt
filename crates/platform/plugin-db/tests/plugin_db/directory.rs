//! A foundation: its functions run while another plugin is logged in.

use serde_json::json;
use sqlx::raw_sql;
use uuid::Uuid;

use crate::support::*;

/// A foundation's schema with one function, owned by a role that may act for the Directory.
async fn install(w: &World) {
    raw_sql(
        "DO $$ BEGIN CREATE ROLE wrapt_test_directory_owner NOLOGIN; EXCEPTION WHEN duplicate_object OR unique_violation THEN NULL; END $$; \
         GRANT wrapt_foundation TO wrapt_test_directory_owner WITH INHERIT TRUE; \
         CREATE SCHEMA test_directory_api AUTHORIZATION wrapt_test_directory_owner; \
         INSERT INTO graph.prefix (prefix, module, entity_type, autodetect) VALUES ('P', 'directory', 'person', true); \
         SET ROLE wrapt_test_directory_owner; \
         CREATE FUNCTION test_directory_api.person_add(p_id uuid, p_owner text) RETURNS bigint \
         LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $f$ \
             SELECT wrapt_foundation_v1.entity_add(p_owner, jsonb_build_object('id', p_id, 'prefix', 'P', \
                 'title', 'Dana Fox', 'visibility', 'org', 'module', 'directory', 'entity_type', 'person')) $f$; \
         CREATE FUNCTION test_directory_api.person_access(p_id uuid, p_acl jsonb, p_origin jsonb) RETURNS uuid[] \
         LANGUAGE sql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $f$ \
             SELECT ARRAY(SELECT wrapt_foundation_v1.entity_set('directory', ARRAY[p_id], jsonb_build_object('acl', p_acl), p_origin)) $f$; \
         REVOKE ALL ON ALL FUNCTIONS IN SCHEMA test_directory_api FROM PUBLIC; \
         GRANT USAGE ON SCHEMA test_directory_api TO wrapt_test_plugin_tasks; \
         GRANT EXECUTE ON ALL FUNCTIONS IN SCHEMA test_directory_api TO wrapt_test_plugin_tasks; \
         RESET ROLE",
    )
    .execute(w.db.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_owner_of_a_foundation_writes_in_the_transaction_of_another_plugin() {
    let w = world().await;
    install(&w).await;
    let person = Uuid::now_v7();
    let add = |owner: &'static str| {
        sqlx::query_scalar::<_, i64>("SELECT test_directory_api.person_add($1, $2)")
            .bind(if owner == "directory" {
                person
            } else {
                Uuid::now_v7()
            })
            .bind(owner)
            .fetch_one(&w.tasks)
    };
    assert_eq!(add("directory").await.unwrap(), 1);
    // Only for a foundation: not for a plugin that is none, nor for one that is not installed.
    assert_eq!(code(add("notes").await), REFUSED);
    assert_eq!(code(add("nobody").await), REFUSED);
    assert_eq!(code(add("@core").await), REFUSED);

    // The plugin itself cannot act for the Directory, and does not own the person.
    let direct = sqlx::query("SELECT wrapt_foundation_v1.entity_add('directory', $1)")
        .bind(json!({"id": Uuid::now_v7(), "prefix": "P", "title": "Eve", "visibility": "org"}))
        .execute(&w.tasks)
        .await;
    assert_eq!(code(direct), REFUSED);
    let rename = sqlx::query("SELECT wrapt_api_v1.entity_set($1, $2, $3)")
        .bind(vec![person])
        .bind(json!({"title": "Eve"}))
        .bind(origin())
        .execute(&w.tasks)
        .await;
    assert_eq!(code(rename), REFUSED);
}

#[tokio::test]
async fn only_the_server_may_leave_the_events_of_a_foundation_out() {
    let w = world().await;
    install(&w).await;
    let person = Uuid::now_v7();
    sqlx::query("SELECT test_directory_api.person_add($1, 'directory')")
        .bind(person)
        .execute(&w.tasks)
        .await
        .unwrap();
    let set = async |pool: &sqlx::PgPool, visibility: &str, origin: serde_json::Value| {
        sqlx::query("SELECT test_directory_api.person_access($1, $2, $3)")
            .bind(person)
            .bind(json!({"visibility": visibility, "principals": []}))
            .bind(origin)
            .execute(pool)
            .await
    };
    let silent = json!({"silent": true});

    // The login of another plugin: the Directory's function acts for the Directory, but it is the
    // plugin that asks for silence.
    assert_eq!(
        code(set(&w.tasks, "restricted", silent.clone()).await),
        "WP422"
    );
    set(w.db.admin(), "restricted", silent).await.unwrap();
    assert!(events(&w, "graph.entity.acl_changed").await.is_empty());
    set(w.db.admin(), "org", origin()).await.unwrap();
    assert_eq!(events(&w, "graph.entity.acl_changed").await.len(), 1);
}
