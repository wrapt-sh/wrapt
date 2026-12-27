//! Placeholder substitution and checksums (plan D2).

use super::Databases;

/// Why a migration file could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RenderError {
    /// `${name}` names no database of the [`Databases`] map.
    #[error("unknown placeholder `${{{0}}}`")]
    UnknownPlaceholder(String),
    /// A `${` without a well-formed `name}`.
    #[error("malformed placeholder at byte {0}")]
    Malformed(usize),
    /// A database name that is not `^[a-z_][a-z0-9_]*$`.
    #[error("invalid database name `{0}`")]
    InvalidName(String),
}

/// Substitutes every `${placeholder}` (also inside string literals). Other `$` and `{...}` are
/// left alone.
///
/// # Errors
/// Unknown or malformed placeholders and invalid substituted names.
pub fn render(sql: &str, dbs: &Databases) -> Result<String, RenderError> {
    let mut out = String::with_capacity(sql.len());
    let mut rest = sql;
    let mut offset = 0;
    while let Some(at) = rest.find("${") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 2..];
        let end = after.find('}').ok_or(RenderError::Malformed(offset + at))?;
        let name = &after[..end];
        if !valid_name(name) {
            return Err(RenderError::Malformed(offset + at));
        }
        let actual = dbs
            .get(name)
            .ok_or_else(|| RenderError::UnknownPlaceholder(name.to_owned()))?;
        if !valid_name(actual) {
            return Err(RenderError::InvalidName(actual.to_owned()));
        }
        out.push_str(actual);
        let consumed = at + 2 + end + 1;
        offset += consumed;
        rest = &rest[consumed..];
    }
    out.push_str(rest);
    Ok(out)
}

/// `^[a-z_][a-z0-9_]*$`
pub(crate) fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b == b'_')
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// SHA-256 (hex, 64 characters) of the file text as written, before substitution.
#[must_use]
pub fn checksum(sql: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(sql.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut hex, b| {
            hex.push_str(&format!("{b:02x}"));
            hex
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dbs() -> Databases {
        Databases::with_prefix("t0abc_", &["analytics", "dim"])
    }

    #[test]
    fn substitutes_everywhere_including_string_literals() {
        let sql = "CREATE TABLE ${analytics}.t (a UInt8) COMMENT '${dim}.x'; \
                   SELECT dictGet('${analytics}.d', 'v', 1) FROM ${dim}.u";
        let out = render(sql, &dbs()).unwrap();
        assert_eq!(
            out,
            "CREATE TABLE t0abc_analytics.t (a UInt8) COMMENT 't0abc_dim.x'; \
             SELECT dictGet('t0abc_analytics.d', 'v', 1) FROM t0abc_dim.u"
        );
    }

    #[test]
    fn identity_map_keeps_names() {
        let d = Databases::identity(&["analytics"]);
        assert_eq!(render("USE ${analytics}", &d).unwrap(), "USE analytics");
    }

    #[test]
    fn unknown_placeholder_is_refused() {
        assert_eq!(
            render("SELECT * FROM ${nope}.t", &dbs()),
            Err(RenderError::UnknownPlaceholder("nope".to_owned()))
        );
    }

    #[test]
    fn malformed_placeholder_is_refused() {
        assert!(matches!(
            render("SELECT ${analytics", &dbs()),
            Err(RenderError::Malformed(_))
        ));
        assert!(matches!(
            render("SELECT ${}", &dbs()),
            Err(RenderError::Malformed(_))
        ));
        assert!(matches!(
            render("SELECT ${A-b}", &dbs()),
            Err(RenderError::Malformed(_))
        ));
    }

    #[test]
    fn invalid_substituted_names_are_refused() {
        for bad in ["Bad", "a-b", "1a", "a b", "", "a;drop"] {
            let d = Databases::identity(&[]).with("x", bad);
            assert_eq!(
                render("SELECT ${x}", &d),
                Err(RenderError::InvalidName(bad.to_owned())),
                "{bad}"
            );
        }
    }

    #[test]
    fn other_dollars_and_braces_are_left_alone() {
        let sql = "SELECT $1, {condition}, {p:String}, '$x', $${analytics}";
        assert_eq!(
            render(sql, &dbs()).unwrap(),
            "SELECT $1, {condition}, {p:String}, '$x', $t0abc_analytics"
        );
    }

    #[test]
    fn checksum_is_sha256_hex_independent_of_databases() {
        let sql = "SELECT 1 FROM ${analytics}.t";
        let c = checksum(sql);
        assert_eq!(c.len(), 64);
        assert!(c.chars().all(|ch| ch.is_ascii_hexdigit()));
        // The checksum is of the text as written: the same whatever the map holds.
        let _ = render(sql, &dbs()).unwrap();
        assert_eq!(c, checksum(sql));
        assert_ne!(c, checksum("SELECT 2 FROM ${analytics}.t"));
        // Known vector: sha256("abc").
        assert_eq!(
            checksum("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
