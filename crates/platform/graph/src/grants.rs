//! The privileges a module role needs on the graph schema, read from `grants.toml` (ADR-0002
//! enforcement 4, plan D4). `xtask` reads the same file to lint and to generate migrations.

use std::sync::OnceLock;

use serde::Deserialize;

const GRANTS_TOML: &str = include_str!("../grants.toml");

/// What a [`Grant`] is granted on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GrantKind {
    /// A schema (`USAGE`).
    Schema,
    /// A table (`schema.table`).
    Table,
    /// Sequences matching a pattern (`graph.key_seq_*`), one per prefix the role owns.
    Sequence,
}

/// One entry of `grants.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The kind of object.
    pub kind: GrantKind,
    /// The schema name, the qualified table name, or the sequence pattern.
    pub name: String,
    /// The privileges the role needs on it, upper case.
    pub privileges: Vec<String>,
    /// For a sequence, which sequences a role needs: `owned-prefix` (those of its own prefixes).
    pub scope: Option<String>,
}

/// A `grants.toml` that cannot be read.
#[derive(Debug, thiserror::Error)]
#[error("grants.toml is not valid: {0}")]
pub struct GrantsError(String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    schema: Vec<SchemaEntry>,
    #[serde(default)]
    table: Vec<TableEntry>,
    #[serde(default)]
    sequence: Vec<SequenceEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchemaEntry {
    name: String,
    privileges: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TableEntry {
    name: String,
    privileges: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SequenceEntry {
    pattern: String,
    privileges: Vec<String>,
    scope: String,
}

/// Parses the text of a `grants.toml`: schema entries first, then tables, then sequences, each in
/// file order.
///
/// # Errors
/// [`GrantsError`] for malformed TOML, an unknown key, an empty privilege list or a privilege that
/// is not upper-case letters.
pub fn parse_grants(text: &str) -> Result<Vec<Grant>, GrantsError> {
    let file: File = toml::from_str(text).map_err(|e| GrantsError(e.to_string()))?;
    let mut out = Vec::new();
    let mut push = |kind, name: String, privileges: Vec<String>, scope| {
        if privileges.is_empty()
            || privileges
                .iter()
                .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_uppercase()))
        {
            return Err(GrantsError(format!(
                "{name}: privileges must be a non-empty list of upper-case names"
            )));
        }
        out.push(Grant {
            kind,
            name,
            privileges,
            scope,
        });
        Ok(())
    };
    for e in file.schema {
        push(GrantKind::Schema, e.name, e.privileges, None)?;
    }
    for e in file.table {
        push(GrantKind::Table, e.name, e.privileges, None)?;
    }
    for e in file.sequence {
        push(GrantKind::Sequence, e.pattern, e.privileges, Some(e.scope))?;
    }
    Ok(out)
}

/// The privileges a module role needs to call wrapt-graph, from the embedded `grants.toml`.
///
/// # Panics
/// Never at run time: the embedded file is checked by this crate's tests.
#[must_use]
pub fn required_grants() -> &'static [Grant] {
    static GRANTS: OnceLock<Vec<Grant>> = OnceLock::new();
    GRANTS.get_or_init(|| parse_grants(GRANTS_TOML).unwrap_or_else(|e| panic!("embedded {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find<'a>(kind: GrantKind, name: &str) -> &'a Grant {
        required_grants()
            .iter()
            .find(|g| g.kind == kind && g.name == name)
            .unwrap_or_else(|| panic!("no grant for {name}"))
    }

    #[test]
    fn the_schema_entry_is_usage() {
        let g = find(GrantKind::Schema, "graph");
        assert_eq!(g.privileges, ["USAGE"]);
    }

    #[test]
    fn the_table_list_is_the_minimum_the_functions_need() {
        let tables: Vec<(&str, Vec<&str>)> = required_grants()
            .iter()
            .filter(|g| g.kind == GrantKind::Table)
            .map(|g| {
                (
                    g.name.as_str(),
                    g.privileges.iter().map(String::as_str).collect(),
                )
            })
            .collect();
        assert_eq!(
            tables,
            [
                ("graph.prefix", vec!["SELECT"]),
                ("graph.link_kind", vec!["SELECT"]),
                ("graph.entity", vec!["SELECT", "INSERT", "UPDATE"]),
                ("graph.child_counter", vec!["SELECT", "INSERT", "UPDATE"]),
                ("graph.alias", vec!["SELECT", "INSERT", "UPDATE", "DELETE"]),
                ("graph.link", vec!["SELECT", "INSERT", "UPDATE", "DELETE"]),
                (
                    "graph.user_mention",
                    vec!["SELECT", "INSERT", "UPDATE", "DELETE"]
                ),
            ]
        );
    }

    #[test]
    fn no_delete_on_entities_and_no_dangerous_privileges() {
        let entity = find(GrantKind::Table, "graph.entity");
        assert!(!entity.privileges.iter().any(|p| p == "DELETE"));
        for g in required_grants() {
            for p in &g.privileges {
                assert!(
                    !matches!(p.as_str(), "TRUNCATE" | "REFERENCES" | "TRIGGER" | "ALL"),
                    "{} grants {p}",
                    g.name
                );
            }
        }
    }

    #[test]
    fn the_sequence_entry_is_a_per_prefix_pattern() {
        let g = find(GrantKind::Sequence, "graph.key_seq_*");
        assert_eq!(g.privileges, ["USAGE"]);
        assert_eq!(g.scope.as_deref(), Some("owned-prefix"));
    }

    #[test]
    fn malformed_files_are_rejected() {
        for bad in [
            "[[table]]\nname = \"graph.x\"\nprivileges = []\n",
            "[[table]]\nname = \"graph.x\"\nprivileges = [\"select\"]\n",
            "[[table]]\nname = \"graph.x\"\n",
            "[[table]]\nname = \"graph.x\"\nprivileges = [\"SELECT\"]\nextra = 1\n",
            "not toml [",
        ] {
            assert!(parse_grants(bad).is_err(), "{bad}");
        }
    }
}
