//! What a plugin's migration may touch: its own schema, and nothing else of the database.
//!
//! The database enforces this at the installation: migrations run as a role that owns only the
//! plugin's schema. [`check_migration`] tells the author before anything is published.
//!
//! The only way out of the schema is a foreign key to the id of a person or of a project.

use std::collections::BTreeSet;

use pg_query::protobuf::AlterTableType;
use serde_json::Value;

/// The tables of Wrapt a plugin's foreign key may point at, by their `id`.
pub const REFERENCES: [(&str, &str); 2] = [("identity", "user"), ("projects", "project")];

/// Statements that change rights, roles or whole schemas, or hide what they do.
const FORBIDDEN: [(&str, &str); 14] = [
    ("GrantStmt", "GRANT and REVOKE"),
    ("GrantRoleStmt", "GRANT and REVOKE of a role"),
    ("AlterDefaultPrivilegesStmt", "ALTER DEFAULT PRIVILEGES"),
    ("CreateRoleStmt", "CREATE ROLE"),
    ("AlterRoleStmt", "ALTER ROLE"),
    ("AlterRoleSetStmt", "ALTER ROLE"),
    ("DropRoleStmt", "DROP ROLE"),
    ("AlterOwnerStmt", "OWNER TO"),
    ("ReassignOwnedStmt", "REASSIGN OWNED"),
    ("CreateSchemaStmt", "CREATE SCHEMA"),
    ("AlterObjectSchemaStmt", "SET SCHEMA"),
    ("CreateExtensionStmt", "CREATE EXTENSION"),
    ("DoStmt", "DO"),
    ("TransactionStmt", "BEGIN and COMMIT"),
];

/// The problems of one migration of the plugin whose schema is `schema`; empty when there are
/// none.
#[must_use]
pub fn check_migration(schema: &str, sql: &str) -> Vec<String> {
    let parsed = match pg_query::parse(sql) {
        Ok(parsed) => parsed,
        Err(e) => return vec![format!("is not valid SQL: {e}")],
    };
    let tree = match serde_json::to_value(&parsed.protobuf) {
        Ok(tree) => tree,
        Err(e) => return vec![format!("cannot be read: {e}")],
    };
    let mut check = Check {
        schema,
        with: BTreeSet::new(),
        problems: BTreeSet::new(),
    };
    check.names_of_with(&tree);
    check.walk(&tree);
    check.problems.into_iter().collect()
}

struct Check<'a> {
    schema: &'a str,
    /// The names that `WITH` gives to a part of a statement: they are not tables.
    with: BTreeSet<String>,
    problems: BTreeSet<String>,
}

/// The parts of a qualified name: `[{"node": {"String": {"sval": "a"}}}, ...]`, also when the
/// parser wraps the list in a node.
fn name_parts(value: &Value) -> Vec<&str> {
    value
        .pointer("/node/List/items")
        .unwrap_or(value)
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|part| part.pointer("/node/String/sval").and_then(Value::as_str))
        .collect()
}

impl Check<'_> {
    fn names_of_with(&mut self, value: &Value) {
        match value {
            Value::Object(map) => {
                if let Some(name) = map.get("ctename").and_then(Value::as_str) {
                    self.with.insert(name.to_owned());
                }
                map.values().for_each(|v| self.names_of_with(v));
            }
            Value::Array(items) => items.iter().for_each(|v| self.names_of_with(v)),
            _ => {}
        }
    }

    fn walk(&mut self, value: &Value) {
        match value {
            Value::Array(items) => items.iter().for_each(|v| self.walk(v)),
            Value::Object(map) => {
                for (kind, what) in FORBIDDEN {
                    if map.contains_key(kind) {
                        self.problems
                            .insert(format!("{what} is not allowed in a plugin's migration"));
                    }
                }
                let owner = i64::from(AlterTableType::AtChangeOwner as i32);
                if map.contains_key("newowner")
                    && map.get("subtype").and_then(Value::as_i64) == Some(owner)
                {
                    self.problems
                        .insert("OWNER TO is not allowed in a plugin's migration".to_owned());
                }
                if let Some(name) = map.get("relname").and_then(Value::as_str)
                    && let Some(schema) = map.get("schemaname").and_then(Value::as_str)
                {
                    self.table(schema, name);
                }
                // Types, functions and the objects of DROP and COMMENT.
                for key in [
                    "names", "funcname", "objname", "objects", "object", "defnames",
                ] {
                    if let Some(named) = map.get(key) {
                        self.qualified(named);
                    }
                }
                for (key, child) in map {
                    if key == "pktable" && Self::is_reference(child, map.get("pk_attrs")) {
                        continue;
                    }
                    self.walk(child);
                }
            }
            _ => {}
        }
    }

    /// Whether a foreign key points at the id of a person or of a project.
    fn is_reference(table: &Value, columns: Option<&Value>) -> bool {
        let part = |key: &str| table.get(key).and_then(Value::as_str).unwrap_or_default();
        let columns = columns.map(name_parts).unwrap_or_default();
        REFERENCES.contains(&(part("schemaname"), part("relname"))) && columns == ["id"]
    }

    fn table(&mut self, schema: &str, name: &str) {
        if schema == self.schema || (schema.is_empty() && self.with.contains(name)) {
            return;
        }
        self.problems.insert(if schema.is_empty() {
            format!("{name}: write the schema, {}.{name}", self.schema)
        } else {
            format!(
                "{schema}.{name} is outside the schema {}. Only a foreign key to \
                 identity.\"user\" (id) or projects.project (id) may leave it",
                self.schema
            )
        });
    }

    fn qualified(&mut self, value: &Value) {
        let parts = name_parts(value);
        if let [schema, rest @ ..] = parts.as_slice()
            && !rest.is_empty()
            && ![self.schema, "pg_catalog", "public"].contains(schema)
        {
            self.problems.insert(format!(
                "{} is outside the schema {}",
                parts.join("."),
                self.schema
            ));
        }
        if let Some(items) = value.as_array() {
            // A list of names, each a list of its own.
            for item in items {
                if item.pointer("/node/List").is_some() {
                    self.qualified(item);
                }
            }
        }
    }
}
