//! The checked-in global lists (ADR-0055 sections 4 and 5), parsed once from `lists/*.txt`.
//!
//! A malformed line is a bug in the repository, caught by this crate's tests, never at run time.

use crate::host::{HostError, HostPattern};

const ALLOW: &str = include_str!("../lists/allow.txt");
const DENY: &str = include_str!("../lists/deny.txt");
const DOCS: &str = include_str!("../lists/docs.txt");

/// A line of a list file that did not parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{list} list, line {line}: {source}")]
pub struct ListError {
    /// Which list (`allow`, `deny`, `docs`).
    pub list: &'static str,
    /// 1-based line number.
    pub line: usize,
    /// What was wrong.
    #[source]
    pub source: HostError,
}

/// The global allow-list, deny-list and curated documentation list.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GlobalLists {
    /// Hosts every sandbox may reach.
    pub allow: Vec<HostPattern>,
    /// Hosts nobody may reach; wins over every allow source.
    pub deny: Vec<HostPattern>,
    /// Documentation hosts `internet.fetch` may reach in addition to the allow set.
    pub docs: Vec<HostPattern>,
}

/// Parses one list: one pattern per line, `#` starts a comment (whole-line or trailing).
///
/// # Errors
///
/// [`ListError`] naming the first bad line.
pub fn parse_list(list: &'static str, text: &str) -> Result<Vec<HostPattern>, ListError> {
    let mut out = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let pattern = HostPattern::parse(line).map_err(|source| ListError {
            list,
            line: i + 1,
            source,
        })?;
        if !out.contains(&pattern) {
            out.push(pattern);
        }
    }
    Ok(out)
}

impl GlobalLists {
    /// Parses the three lists from text.
    ///
    /// # Errors
    ///
    /// [`ListError`] naming the first bad line.
    pub fn parse(allow: &str, deny: &str, docs: &str) -> Result<Self, ListError> {
        Ok(Self {
            allow: parse_list("allow", allow)?,
            deny: parse_list("deny", deny)?,
            docs: parse_list("docs", docs)?,
        })
    }

    /// The lists checked into this crate.
    ///
    /// # Panics
    ///
    /// Never at run time: the crate's tests parse the same files.
    #[must_use]
    #[allow(clippy::expect_used, reason = "the files are compiled in and tested")]
    pub fn builtin() -> Self {
        Self::parse(ALLOW, DENY, DOCS).expect("lists/*.txt are checked by this crate's tests")
    }
}
