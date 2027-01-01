//! What went wrong with a plugin: in words for the server's log, and in words for the plugin's
//! administrators.

use std::fmt;

use wrapt_plugin_link::LinkError;

/// What went wrong with a plugin. As a text it has the words of Wrapt only, because the server's
/// log can leave the server. What comes from the plugin may name people: the end of its log, a
/// message of its SQL, a value that Wrapt did not take. It stays beside them, for the page of the
/// plugin.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Problem {
    ours: String,
    /// Empty when there is nothing.
    theirs: String,
}

impl Problem {
    /// `ours` in the words of Wrapt, `theirs` from the plugin.
    pub(crate) fn with(ours: impl Into<String>, theirs: impl fmt::Display) -> Self {
        Self {
            ours: ours.into(),
            theirs: theirs.to_string(),
        }
    }

    /// The program was asked to do something and did not.
    pub(crate) fn asked(doing: &str, error: &LinkError) -> Self {
        let ours = format!("{doing}: {error}");
        match error {
            LinkError::Refused { code, detail, .. } => Self::with(ours, format!("{code} {detail}")),
            _ => ours.into(),
        }
    }

    /// The same, with `begin` in front.
    pub(crate) fn after(mut self, begin: &str) -> Self {
        self.ours.insert_str(0, begin);
        self
    }

    /// Both.
    pub(crate) fn and(mut self, other: &Self) -> Self {
        self.ours = format!("{self}; and {other}");
        self.and_theirs(&other.theirs)
    }

    /// The same, with more from the plugin.
    pub(crate) fn and_theirs(mut self, more: &str) -> Self {
        if !self.theirs.is_empty() && !more.is_empty() {
            self.theirs.push_str("; ");
        }
        self.theirs.push_str(more);
        self
    }

    /// Everything, for the administrators of the plugin: for its page and for the answer to the
    /// one who changes it. Never for the server's log.
    pub(crate) fn for_administrators(&self) -> String {
        if self.theirs.is_empty() {
            self.ours.clone()
        } else {
            format!("{}: {}", self.ours, self.theirs)
        }
    }
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.ours)
    }
}

impl fmt::Debug for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Problem({:?})", self.ours)
    }
}

impl From<String> for Problem {
    fn from(ours: String) -> Self {
        Self::with(ours, "")
    }
}

impl From<&str> for Problem {
    fn from(ours: &str) -> Self {
        Self::with(ours, "")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_administrators_read_the_words_of_the_plugin() {
        let refused = LinkError::Refused {
            status: 500,
            code: "Ann".to_owned(),
            detail: "Example".to_owned(),
        };
        let problem = Problem::asked("the program could not be paused", &refused)
            .after("the update: ")
            .and(&Problem::with("a migration failed", "no Northwind"))
            .and_theirs("its log ends with: Ben");
        let ours = "the update: the program could not be paused: the other side answered 500; \
                    and a migration failed";
        assert_eq!(problem.to_string(), ours);
        assert_eq!(format!("{problem:?}"), format!("Problem({ours:?})"));
        assert_eq!(
            problem.for_administrators(),
            format!("{ours}: Ann Example; no Northwind; its log ends with: Ben")
        );
        let plain = Problem::from("the server stops");
        assert_eq!(plain.for_administrators(), "the server stops");
    }
}
