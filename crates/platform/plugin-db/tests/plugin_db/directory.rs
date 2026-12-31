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
         REVOKE ALL ON FUNCTION test_directory_api.person_add FROM PUBLIC; \
         GRANT USAGE ON SCHEMA test_directory_api TO wrapt_test_plugin_tasks; \
         GRANT EXECUTE ON FUNCTION test_directory_api.person_add TO wrapt_test_plugin_tasks; \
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
