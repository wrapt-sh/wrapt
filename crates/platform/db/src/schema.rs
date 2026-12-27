//! A validated Postgres schema name (ADR-0003, plan D3).

use std::borrow::Cow;
use std::fmt;

/// Longest schema name: `harness_<schema>` must fit in Postgres's 63-byte identifier limit.
pub const MAX_SCHEMA_LEN: usize = 55;

/// Why a schema name was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SchemaError {
    /// The name is empty.
    #[error("schema name is empty")]
    Empty,
    /// The name is longer than 55 bytes.
    #[error("schema name is longer than 55 bytes")]
    TooLong,
    /// The first character is not a lowercase ASCII letter.
    #[error("schema name must start with a lowercase ASCII letter")]
    BadStart,
    /// The name contains a character outside `[a-z0-9_]`.
    #[error("schema name may contain only lowercase ASCII letters, digits and underscores")]
    BadChar,
    /// The name is one Postgres or Wrapt reserves.
    #[error("schema name is reserved (public, information_schema, pg_*, migrator, app)")]
    Reserved,
}

const fn bytes_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn bytes_start_with(a: &[u8], prefix: &[u8]) -> bool {
    if a.len() < prefix.len() {
        return false;
    }
    let mut i = 0;
    while i < prefix.len() {
        if a[i] != prefix[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn validate(name: &str) -> Result<(), SchemaError> {
    let b = name.as_bytes();
    if b.is_empty() {
        return Err(SchemaError::Empty);
    }
    if b.len() > MAX_SCHEMA_LEN {
        return Err(SchemaError::TooLong);
    }
    if !b[0].is_ascii_lowercase() {
        return Err(SchemaError::BadStart);
    }
    let mut i = 1;
    while i < b.len() {
        let c = b[i];
        if !(c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_') {
            return Err(SchemaError::BadChar);
        }
        i += 1;
    }
    if bytes_eq(b, b"public")
        || bytes_eq(b, b"information_schema")
        || bytes_eq(b, b"migrator")
        || bytes_eq(b, b"app")
        || bytes_start_with(b, b"pg_")
    {
        return Err(SchemaError::Reserved);
    }
    Ok(())
}

/// A validated schema name: `[a-z][a-z0-9_]*`, at most 55 bytes, and not `public`,
/// `information_schema`, `pg_*`, `migrator` or `app` (the last two would make the roles
/// `harness_migrator` and `harness_app` ambiguous).
///
/// Each migrating crate declares its schema as a constant. A bad literal fails the build:
///
/// ```
/// use wrapt_db::Schema;
/// const TASKS: Schema = Schema::new("tasks");
/// assert_eq!(TASKS.role(), "harness_tasks");
/// ```
///
/// ```compile_fail
/// use wrapt_db::Schema;
/// const BAD: Schema = Schema::new("Tasks");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Schema(Cow<'static, str>);

impl Schema {
    /// A schema from a literal.
    ///
    /// # Panics
    /// Panics when the name is invalid; in a `const` this is a compile error.
    #[must_use]
    pub const fn new(name: &'static str) -> Schema {
        match validate(name) {
            Ok(()) => Schema(Cow::Borrowed(name)),
            Err(SchemaError::Empty) => panic!("invalid schema name: empty"),
            Err(SchemaError::TooLong) => panic!("invalid schema name: longer than 55 bytes"),
            Err(SchemaError::BadStart) => {
                panic!("invalid schema name: must start with a lowercase ASCII letter")
            }
            Err(SchemaError::BadChar) => {
                panic!("invalid schema name: only lowercase ASCII letters, digits and underscores")
            }
            Err(SchemaError::Reserved) => panic!("invalid schema name: reserved"),
        }
    }

    /// Validates a name read at run time.
    ///
    /// # Errors
    /// [`SchemaError`] naming the first rule the name breaks.
    pub fn parse(name: &str) -> Result<Schema, SchemaError> {
        validate(name)?;
        Ok(Schema(Cow::Owned(name.to_owned())))
    }

    /// The schema name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.0
    }

    /// The role that has DML on this schema: `harness_<schema>`.
    #[must_use]
    pub fn role(&self) -> String {
        format!("harness_{}", self.0)
    }
}

impl fmt::Display for Schema {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_names() {
        for name in ["tasks", "fx_widgets", "a", "a1_b2", &"a".repeat(55)] {
            assert_eq!(Schema::parse(name).unwrap().name(), name);
        }
    }

    #[test]
    fn rejects_invalid_names() {
        let long = "a".repeat(56);
        let cases: [(&str, SchemaError); 10] = [
            ("", SchemaError::Empty),
            ("Tasks", SchemaError::BadStart),
            ("1tasks", SchemaError::BadStart),
            ("_tasks", SchemaError::BadStart),
            ("my-schema", SchemaError::BadChar),
            ("taSks", SchemaError::BadChar),
            (&long, SchemaError::TooLong),
            ("public", SchemaError::Reserved),
            ("pg_x", SchemaError::Reserved),
            ("information_schema", SchemaError::Reserved),
        ];
        for (name, err) in cases {
            assert_eq!(Schema::parse(name), Err(err), "{name}");
        }
        for name in ["migrator", "app"] {
            assert_eq!(Schema::parse(name), Err(SchemaError::Reserved), "{name}");
        }
    }

    #[test]
    fn pg_prefix_needs_the_underscore() {
        assert!(Schema::parse("pgx").is_ok());
        assert!(Schema::parse("apple").is_ok());
    }

    #[test]
    fn role_name_is_prefixed() {
        assert_eq!(Schema::new("tasks").role(), "harness_tasks");
        assert_eq!(Schema::parse("fx_a").unwrap().role(), "harness_fx_a");
        assert_eq!(Schema::new("tasks").to_string(), "tasks");
    }

    #[test]
    fn longest_role_fits_the_identifier_limit() {
        let s = Schema::parse(&"a".repeat(55)).unwrap();
        assert_eq!(s.role().len(), 63);
    }

    #[test]
    #[should_panic(expected = "invalid schema name")]
    fn new_panics_on_a_bad_name() {
        let _ = Schema::new(std::hint::black_box("Bad"));
    }
}
