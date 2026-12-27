//! Key sequence names and statements (ADR-0008, plan KR4 D2).
//!
//! One Postgres sequence per registered prefix, `graph.key_seq_<lower(prefix)>`, holds the next
//! number of that prefix. The name and the two statements are produced here, in one place, so
//! that `xtask new-prefix`, key allocation and the test support cannot drift. Plain string
//! functions: no IO.

use super::{MAX_NUMBER, Prefix};

/// A role name that is not `harness_[a-z][a-z0-9_]*`.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid role name {0:?}: expected harness_[a-z][a-z0-9_]*")]
pub struct InvalidRole(pub String);

/// The qualified sequence name for a prefix, e.g. `graph.key_seq_th` for `TH`.
#[must_use]
pub fn sequence_name(prefix: Prefix) -> String {
    format!("graph.key_seq_{}", prefix.as_str().to_ascii_lowercase())
}

/// `CREATE SEQUENCE` for a prefix; the maximum is the grammar's 12 digits.
#[must_use]
pub fn create_sequence_sql(prefix: Prefix) -> String {
    format!(
        "CREATE SEQUENCE {} AS bigint MAXVALUE {MAX_NUMBER};",
        sequence_name(prefix)
    )
}

/// `GRANT USAGE ON SEQUENCE` for a prefix to a module role.
///
/// # Errors
/// Fails unless `role` matches `harness_[a-z][a-z0-9_]*`.
pub fn grant_usage_sql(prefix: Prefix, role: &str) -> Result<String, InvalidRole> {
    let ok = role.strip_prefix("harness_").is_some_and(|rest| {
        rest.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
            && rest
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    });
    if !ok {
        return Err(InvalidRole(role.to_owned()));
    }
    Ok(format!(
        "GRANT USAGE ON SEQUENCE {} TO {role};",
        sequence_name(prefix)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case("T", "graph.key_seq_t")]
    #[case("TH", "graph.key_seq_th")]
    #[case("ABCD", "graph.key_seq_abcd")]
    fn sequence_names(#[case] prefix: &str, #[case] expected: &str) {
        assert_eq!(sequence_name(Prefix::new(prefix)), expected);
    }

    #[test]
    fn create_statement() {
        assert_eq!(
            create_sequence_sql(Prefix::new("T")),
            "CREATE SEQUENCE graph.key_seq_t AS bigint MAXVALUE 999999999999;"
        );
    }

    #[test]
    fn grant_statement() {
        assert_eq!(
            grant_usage_sql(Prefix::new("T"), "harness_tasks").unwrap(),
            "GRANT USAGE ON SEQUENCE graph.key_seq_t TO harness_tasks;"
        );
        assert_eq!(
            grant_usage_sql(Prefix::new("TH"), "harness_a1_b").unwrap(),
            "GRANT USAGE ON SEQUENCE graph.key_seq_th TO harness_a1_b;"
        );
    }

    #[rstest]
    #[case("bob")]
    #[case("harness_X")]
    #[case("harness_a;drop")]
    #[case("harness_")]
    #[case("harness_1a")]
    #[case("harness_a b")]
    #[case("Wrapt_a")]
    #[case("")]
    #[case("harness_é")]
    fn invalid_roles_are_rejected(#[case] role: &str) {
        assert_eq!(
            grant_usage_sql(Prefix::new("T"), role),
            Err(InvalidRole(role.to_owned()))
        );
    }
}
