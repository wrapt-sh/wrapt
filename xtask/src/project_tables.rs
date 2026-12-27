//! The project-column inventory (ADR-0112, PJ1a T7).
//!
//! `crates/services/projects/impl/project_tables.toml` lists the tables that must carry a
//! project column, one `[[table]]` per table with `name = "schema.table"` and an optional
//! `column` (default `project_id`; `tasks.task` uses `platform_project_id`, ADR-0112). PJ1a ships only
//! `graph.entity`; a module package adds its rows when it adopts projects, so the rule never
//! blocks a table nobody has listed. The rule reads the workspace's migrations: a listed table
//! needs a `CREATE TABLE` with a `project_id` column or an `ALTER TABLE .. ADD COLUMN project_id`.

use std::collections::BTreeSet;
use std::path::Path;

use pg_query::protobuf::AlterTableType;
use serde_json::Value;

use crate::metadata::Workspace;
use crate::sql_lint;

/// The inventory file, relative to the workspace root.
pub const INVENTORY_PATH: &str = "crates/services/projects/impl/project_tables.toml";

/// The column a listed table must have unless its row names another one.
pub const COLUMN: &str = "project_id";

/// One inventory row: `schema.table` and the project column it must carry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub table: String,
    pub column: String,
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
}

/// Parses the inventory into rows.
///
/// # Errors
/// A message when the text is not the documented shape.
pub fn parse_inventory(text: &str) -> Result<Vec<Row>, String> {
    let table: toml::Table = toml::from_str(text).map_err(|e| format!("invalid TOML: {e}"))?;
    let mut names = Vec::new();
    match table.get("table") {
        None => {}
        Some(toml::Value::Array(items)) => {
            for item in items {
                let name = item
                    .get("name")
                    .and_then(toml::Value::as_str)
                    .ok_or("every [[table]] needs a string `name`")?;
                let ok = name.split_once('.').is_some_and(|(s, t)| {
                    !s.is_empty()
                        && !t.is_empty()
                        && !t.contains('.')
                        && name.bytes().all(|c| {
                            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'_' | b'.')
                        })
                });
                if !ok {
                    return Err(format!("`{name}` is not a `schema.table` name"));
                }
                let column = match item.get("column") {
                    None => COLUMN,
                    Some(toml::Value::String(c)) if is_ident(c) => c.as_str(),
                    Some(_) => {
                        return Err(format!(
                            "`column` of `{name}` must be a lowercase identifier string"
                        ));
                    }
                };
                names.push(Row {
                    table: name.to_owned(),
                    column: column.to_owned(),
                });
            }
        }
        Some(_) => return Err("`table` must be an array of tables ([[table]])".to_owned()),
    }
    Ok(names)
}

fn rel_name(body: &Value) -> Option<String> {
    let rel = body.get("relation")?;
    let schema = rel.get("schemaname").and_then(Value::as_str)?;
    let table = rel.get("relname").and_then(Value::as_str)?;
    Some(format!("{schema}.{table}"))
}

/// `(table, column)` pairs for the `wanted` columns in `sql`: the `CREATE TABLE`s that declare
/// them and the `ALTER TABLE .. ADD COLUMN`s.
fn tables_with_column(
    sql: &str,
    wanted: &BTreeSet<&str>,
) -> Result<BTreeSet<(String, String)>, String> {
    let (_, stmts) = sql_lint::parse(sql)?;
    let mut out = BTreeSet::new();
    for (kind, body) in &stmts {
        let Some(name) = rel_name(body) else {
            continue;
        };
        let named = |def: &Value| {
            def.pointer("/node/ColumnDef/colname")
                .and_then(Value::as_str)
                .filter(|c| wanted.contains(c))
                .map(str::to_owned)
        };
        match kind.as_str() {
            "CreateStmt" => {
                let elts = body.get("table_elts").and_then(Value::as_array);
                for column in elts.into_iter().flatten().filter_map(named) {
                    out.insert((name.clone(), column));
                }
            }
            "AlterTableStmt" => {
                let cmds = body.get("cmds").and_then(Value::as_array);
                for cmd in cmds.into_iter().flatten() {
                    let cmd = cmd.pointer("/node/AlterTableCmd");
                    if cmd.and_then(|c| c.get("subtype")).and_then(Value::as_i64)
                        == Some(AlterTableType::AtAddColumn as i64)
                        && let Some(column) = cmd.and_then(|c| c.get("def")).and_then(named)
                    {
                        out.insert((name.clone(), column));
                    }
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn sql_files(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            sql_files(&p, out);
        } else if p.extension().is_some_and(|x| x == "sql") {
            out.push(p);
        }
    }
}

/// The rule: every table of the inventory has its project column in the migrations. Without
/// the inventory file nothing is checked.
#[must_use]
pub fn check(ws: &Workspace) -> Vec<String> {
    let path = ws.root.join(INVENTORY_PATH);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    let listed = match parse_inventory(&text) {
        Ok(l) => l,
        Err(e) => return vec![format!("error: {INVENTORY_PATH}: {e}")],
    };
    if listed.is_empty() {
        return Vec::new();
    }
    let wanted: BTreeSet<&str> = listed.iter().map(|r| r.column.as_str()).collect();
    let mut have = BTreeSet::new();
    let mut files = Vec::new();
    for m in &ws.members {
        sql_files(&ws.root.join(&m.dir).join("migrations"), &mut files);
    }
    files.sort();
    for f in files {
        // A file that does not parse is reported by the migration lint; skip it here.
        if let Ok(sql) = std::fs::read_to_string(&f)
            && let Ok(found) = tables_with_column(&sql, &wanted)
        {
            have.extend(found);
        }
    }
    listed
        .into_iter()
        .filter(|r| !have.contains(&(r.table.clone(), r.column.clone())))
        .map(
            |Row {
                 table: t,
                 column: c,
             }| {
                format!(
                    "error: {t} is listed in {INVENTORY_PATH} but no migration gives it a \
                 `{c}` column. Add `ALTER TABLE {t} ADD COLUMN {c} uuid` in the \
                 table's own migrations (ADR-0112), or remove the row until the module adopts \
                 projects."
                )
            },
        )
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_shape() {
        let row = |t: &str, c: &str| Row {
            table: t.into(),
            column: c.into(),
        };
        assert_eq!(
            parse_inventory("[[table]]\nname = \"graph.entity\"\n").unwrap(),
            [row("graph.entity", "project_id")]
        );
        assert_eq!(
            parse_inventory("[[table]]\nname = \"tasks.task\"\ncolumn = \"platform_project_id\"\n")
                .unwrap(),
            [row("tasks.task", "platform_project_id")]
        );
        assert!(parse_inventory("").unwrap().is_empty());
        for bad in [
            "[[table]]\n",
            "[[table]]\nname = \"entity\"\n",
            "table = 1\n",
            "[[table]]\nname = \"a.b\"\ncolumn = 3\n",
            "[[table]]\nname = \"a.b\"\ncolumn = \"Bad-Col\"\n",
        ] {
            assert!(parse_inventory(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn column_forms() {
        let wanted = BTreeSet::from(["project_id", "platform_project_id"]);
        let found = tables_with_column(
            "CREATE TABLE a.x (id uuid, project_id uuid);\n\
             CREATE TABLE a.y (id uuid);\n\
             ALTER TABLE a.y ADD COLUMN project_id uuid NULL;\n\
             ALTER TABLE a.w ADD COLUMN platform_project_id uuid;\n\
             ALTER TABLE a.z ADD COLUMN other uuid;",
            &wanted,
        )
        .unwrap();
        let pair = |t: &str, c: &str| (t.to_owned(), c.to_owned());
        assert_eq!(
            found.into_iter().collect::<Vec<_>>(),
            [
                pair("a.w", "platform_project_id"),
                pair("a.x", "project_id"),
                pair("a.y", "project_id")
            ]
        );
    }
}
