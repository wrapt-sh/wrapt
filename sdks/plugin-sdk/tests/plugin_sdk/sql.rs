//! A plugin's migration stays inside the plugin's schema.
#![cfg(feature = "sql")]

use wrapt_plugin_sdk::sql::check_migration;

fn problems(sql: &str) -> Vec<String> {
    check_migration("counters", sql)
}

#[test]
fn the_own_schema_and_the_two_references_are_allowed() {
    let sql = r#"
        SET lock_timeout = '5s';
        CREATE TABLE counters.counter (
            id uuid PRIMARY KEY,
            name text NOT NULL CHECK (length(name) < 100),
            created_by uuid NOT NULL REFERENCES identity."user" (id),
            project_id uuid,
            created_at timestamptz NOT NULL DEFAULT now(),
            FOREIGN KEY (project_id) REFERENCES projects.project (id) NOT VALID
        );
        ALTER TABLE counters.counter
            ADD COLUMN parent_id uuid REFERENCES counters.counter (id);
        CREATE INDEX counter_name_idx ON counters.counter USING gin (name public.gin_trgm_ops);
        CREATE FUNCTION counters.touch() RETURNS trigger LANGUAGE plpgsql
            AS $$ BEGIN RETURN new; END $$;
        CREATE TRIGGER touch BEFORE UPDATE ON counters.counter
            FOR EACH ROW EXECUTE FUNCTION counters.touch();
        WITH old AS (SELECT id FROM counters.counter)
            UPDATE counters.counter c SET name = 'x' FROM old WHERE old.id = c.id;
        DROP TABLE counters.counter;
    "#;
    assert_eq!(problems(sql), Vec::<String>::new());
}

#[test]
fn everything_else_is_a_problem() {
    for sql in [
        "GRANT SELECT ON graph.entity TO harness_counters",
        "GRANT harness_counters TO somebody",
        "ALTER DEFAULT PRIVILEGES IN SCHEMA counters GRANT SELECT ON TABLES TO PUBLIC",
        "CREATE TABLE counter (id uuid)",
        "CREATE TABLE tasks.counter (id uuid)",
        "CREATE TABLE counters.a (id uuid REFERENCES graph.entity (id))",
        "CREATE TABLE counters.a (mail text REFERENCES identity.\"user\" (email))",
        "CREATE TABLE counters.a (id uuid REFERENCES identity.\"user\")",
        "INSERT INTO counters.a SELECT id FROM identity.\"user\"",
        "UPDATE graph.entity SET title = ''",
        "CREATE VIEW counters.v AS SELECT * FROM graph.entity",
        "SELECT directory.merge()",
        "DROP TABLE tasks.task",
        "DROP FUNCTION graph.touch()",
        "COMMENT ON TABLE tasks.task IS 'x'",
        "ALTER TABLE counters.a OWNER TO postgres",
        "ALTER TABLE counters.a SET SCHEMA public",
        "CREATE SCHEMA more",
        "CREATE EXTENSION hstore",
        "DO $$ BEGIN END $$",
        "COMMIT",
        "CREATE TABL",
    ] {
        assert!(!problems(sql).is_empty(), "allowed: {sql}");
    }
}
