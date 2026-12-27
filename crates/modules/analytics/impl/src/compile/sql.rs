//! The SQL builder (plan DT4 D9, D21): SQL text plus typed query parameters. A user string is
//! only ever a parameter value; identifiers come from the allow-list in `fields.rs` or from a
//! validated pattern, and are back-quoted.

use wrapt_analytics_api::{SqlParam, SqlValue};
use wrapt_core::FieldError;

use super::CompileResult;

/// The real (possibly test-prefixed) database names the query reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dbs {
    /// The `analytics` database.
    pub analytics: String,
    /// The `dim` database.
    pub dim: String,
    /// The database Revenue publishes its stable views in (`revenue_api`, ADR-0075 section 4).
    pub revenue_api: String,
}

impl Dbs {
    /// Database names, checked: a name is letters, digits and underscores.
    ///
    /// # Errors
    /// A name that is not a plain identifier.
    pub fn new(analytics: &str, dim: &str) -> CompileResult<Self> {
        for name in [analytics, dim] {
            if !is_plain_ident(name) {
                return Err(FieldError::new(
                    "/databases",
                    "invalid_database",
                    "a database name is letters, digits and underscores",
                ));
            }
        }
        Ok(Self {
            analytics: analytics.to_owned(),
            dim: dim.to_owned(),
            revenue_api: "revenue_api".to_owned(),
        })
    }

    /// The same names with another `revenue_api` database (tests, prefixed names).
    ///
    /// # Errors
    /// A name that is not a plain identifier.
    pub fn with_revenue_api(mut self, name: &str) -> CompileResult<Self> {
        if !is_plain_ident(name) {
            return Err(FieldError::new(
                "/databases",
                "invalid_database",
                "a database name is letters, digits and underscores",
            ));
        }
        name.clone_into(&mut self.revenue_api);
        Ok(self)
    }

    /// The names a ClickHouse handle carries (`analytics`, `dim` and `revenue_api`; the
    /// placeholder itself when the handle maps nothing).
    ///
    /// # Errors
    /// A configured name that is not a plain identifier.
    pub fn from_handle(handle: &wrapt_clickhouse::ClickHouse) -> CompileResult<Self> {
        let dbs = handle.databases();
        Self::new(
            dbs.get("analytics").unwrap_or("analytics"),
            dbs.get("dim").unwrap_or("dim"),
        )?
        .with_revenue_api(dbs.get("revenue_api").unwrap_or("revenue_api"))
    }
}

fn is_plain_ident(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// SQL and its parameters, ready to run.
#[derive(Debug, Clone, PartialEq)]
pub struct Compiled {
    /// ClickHouse SQL with `{name:Type}` placeholders.
    pub sql: String,
    /// The parameters.
    pub params: Vec<SqlParam>,
}

/// Collects parameters and numbers them `p1`, `p2`, ...
#[derive(Debug, Default)]
pub struct SqlBuilder {
    params: Vec<SqlParam>,
    text: String,
}

impl SqlBuilder {
    /// An empty builder.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `value` and returns its placeholder, `{pN:Type}`.
    pub fn param(&mut self, value: SqlValue) -> String {
        let name = format!("p{}", self.params.len() + 1);
        let placeholder = format!("{{{name}:{}}}", value.ch_type());
        self.params.push(SqlParam { name, value });
        placeholder
    }

    /// Appends SQL text built from code, never from a user string.
    pub fn push(&mut self, sql: &str) -> &mut Self {
        self.text.push_str(sql);
        self
    }

    /// The parameters registered so far.
    #[must_use]
    pub fn params(&self) -> &[SqlParam] {
        &self.params
    }

    /// The text appended with [`SqlBuilder::push`] and the parameters.
    #[must_use]
    pub fn finish(self) -> Compiled {
        Compiled {
            sql: self.text,
            params: self.params,
        }
    }

    /// The parameters and `sql` as the final statement.
    #[must_use]
    pub fn finish_with(self, sql: String) -> Compiled {
        Compiled {
            sql,
            params: self.params,
        }
    }
}

/// A back-quoted identifier: `[A-Za-z_$][A-Za-z0-9_$]{0,63}`.
///
/// # Errors
/// The text is not such an identifier.
pub fn quote_ident(name: &str) -> CompileResult<String> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if valid {
        Ok(format!("`{name}`"))
    } else {
        Err(FieldError::new(
            "",
            "invalid_identifier",
            "an identifier is letters, digits, `_` or `$`",
        ))
    }
}

/// `column.\`a\`.\`b\`` for a JSON path whose segments are validated.
///
/// # Errors
/// An empty path or a segment that is not an identifier.
pub fn json_path(column: &str, segments: &[String]) -> CompileResult<String> {
    if segments.is_empty() {
        return Err(FieldError::new(
            "",
            "invalid_identifier",
            "empty property path",
        ));
    }
    let mut out = column.to_owned();
    for segment in segments {
        out.push('.');
        out.push_str(&quote_ident(segment)?);
    }
    Ok(out)
}
