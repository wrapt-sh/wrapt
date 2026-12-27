//! The privileges a module role needs on the jobs schema, read from `grants.toml` (ADR-0002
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
}

/// One entry of `grants.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grant {
    /// The kind of object.
    pub kind: GrantKind,
    /// The schema name or the qualified table name.
    pub name: String,
    /// The privileges the role needs on it, upper case.
    pub privileges: Vec<String>,
}

/// A `grants.toml` that cannot be read.
#[derive(Debug, thiserror::Error)]
#[error("grants.toml is not valid: {0}")]
pub struct GrantsError(String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    schema: Vec<Entry>,
    #[serde(default)]
    table: Vec<Entry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    name: String,
    privileges: Vec<String>,
}

/// Parses the text of a `grants.toml`: schema entries first, then tables, each in file order.
///
/// # Errors
/// [`GrantsError`] for malformed TOML, an unknown key, an empty privilege list or a privilege that
/// is not upper-case letters.
pub fn parse_grants(text: &str) -> Result<Vec<Grant>, GrantsError> {
    let file: File = toml::from_str(text).map_err(|e| GrantsError(e.to_string()))?;
    let mut out = Vec::new();
    for (kind, entries) in [
        (GrantKind::Schema, file.schema),
        (GrantKind::Table, file.table),
    ] {
        for e in entries {
            if e.privileges.is_empty()
                || e.privileges
                    .iter()
                    .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_uppercase()))
            {
                return Err(GrantsError(format!(
                    "{}: privileges must be a non-empty list of upper-case names",
                    e.name
                )));
            }
            out.push(Grant {
                kind,
                name: e.name,
                privileges: e.privileges,
            });
        }
    }
    Ok(out)
}

/// The privileges a module role needs to call wrapt-jobs, from the embedded `grants.toml`.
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

    fn pairs(kind: GrantKind) -> Vec<(&'static str, Vec<&'static str>)> {
        required_grants()
            .iter()
            .filter(|g| g.kind == kind)
            .map(|g| {
                (
                    g.name.as_str(),
                    g.privileges.iter().map(String::as_str).collect(),
                )
            })
            .collect()
    }

    #[test]
    fn the_schema_needs_usage() {
        assert_eq!(pairs(GrantKind::Schema), [("jobs", vec!["USAGE"])]);
    }

    #[test]
    fn jobs_need_select_and_insert_and_workflow_tables_need_only_insert() {
        assert_eq!(
            pairs(GrantKind::Table),
            [
                ("jobs.job", vec!["SELECT", "INSERT"]),
                ("jobs.workflow_run", vec!["INSERT"]),
                ("jobs.workflow_step", vec!["INSERT"]),
                ("jobs.workflow_signal", vec!["INSERT"]),
            ]
        );
    }

    #[test]
    fn no_dangerous_privileges() {
        for g in required_grants() {
            for p in &g.privileges {
                assert!(
                    !matches!(
                        p.as_str(),
                        "UPDATE" | "DELETE" | "TRUNCATE" | "REFERENCES" | "TRIGGER" | "ALL"
                    ),
                    "{} grants {p}",
                    g.name
                );
            }
        }
    }

    #[test]
    fn malformed_files_are_rejected() {
        for bad in [
            "[[table]]\nname = \"jobs.x\"\nprivileges = []\n",
            "[[table]]\nname = \"jobs.x\"\nprivileges = [\"insert\"]\n",
            "[[table]]\nname = \"jobs.x\"\n",
            "[[table]]\nname = \"jobs.x\"\nprivileges = [\"INSERT\"]\nextra = 1\n",
            "not toml [",
        ] {
            assert!(parse_grants(bad).is_err(), "{bad}");
        }
    }
}
