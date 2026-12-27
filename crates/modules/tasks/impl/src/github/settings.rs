//! The admin setting `tasks.github` (ADR-0035 Decision 5 and 7, plan D4): rule switches,
//! per-repository overrides and done branches, and the GitHub login to Wrapt handle mapping.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::FieldError;
use wrapt_settings::{SettingKey, SettingSpec, SettingValue};

use super::rules::Rule;

/// Most done-branch patterns per repository.
pub const MAX_PATTERNS: usize = 20;
/// Most mapped people.
pub const MAX_PEOPLE: usize = 500;
/// Longest handle after the `@`, as the identity module's grammar allows.
const HANDLE_MAX: usize = 39;

const fn on() -> bool {
    true
}

/// The global switches; every rule is on by default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RuleSwitches {
    /// R1: a branch or draft PR with the key starts the task.
    #[serde(default = "on")]
    pub started: bool,
    /// R2: a PR ready for review moves the task to In review.
    #[serde(default = "on")]
    pub in_review: bool,
    /// R3: a PR merged into a done branch completes the task.
    #[serde(default = "on")]
    pub done: bool,
    /// R4: a PR closed without merge raises a notice (no status change).
    #[serde(default = "on")]
    pub closed_unmerged: bool,
}

impl Default for RuleSwitches {
    fn default() -> Self {
        Self {
            started: true,
            in_review: true,
            done: true,
            closed_unmerged: true,
        }
    }
}

/// A repository's overrides of the global switches; an absent value inherits.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoRuleOverrides {
    /// R1 override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started: Option<bool>,
    /// R2 override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub in_review: Option<bool>,
    /// R3 override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub done: Option<bool>,
    /// R4 override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_unmerged: Option<bool>,
}

/// One repository's settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RepoSettings {
    /// Rule overrides.
    #[serde(default)]
    pub rules: RepoRuleOverrides,
    /// Branches whose merge completes a task; `*` matches any run of characters. Empty means
    /// the repository's default branch.
    #[serde(default)]
    pub done_branches: Vec<String>,
}

/// The `tasks.github` setting value.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GithubSettings {
    /// Global switches.
    #[serde(default)]
    pub rules: RuleSwitches,
    /// Per-repository settings, keyed `owner/name` (case-insensitive, stored lower case).
    #[serde(default)]
    pub repos: BTreeMap<String, RepoSettings>,
    /// GitHub login (case-insensitive, stored lower case) to Wrapt handle, `@maya`.
    #[serde(default)]
    pub people: BTreeMap<String, String>,
}

/// The runtime setting, admin-only, with every rule on by default.
pub const GITHUB: SettingKey<GithubSettings> =
    SettingKey::new("tasks.github", GithubSettings::default);

impl GithubSettings {
    /// Whether `rule` is on for `repo` (`owner/name`): the repository's override wins over the
    /// global switch.
    #[must_use]
    pub fn rule_enabled(&self, rule: Rule, repo: &str) -> bool {
        let global = match rule {
            Rule::Started => self.rules.started,
            Rule::InReview => self.rules.in_review,
            Rule::Done => self.rules.done,
            Rule::ClosedUnmerged => self.rules.closed_unmerged,
        };
        let Some(repo) = self.repos.get(&repo.to_ascii_lowercase()) else {
            return global;
        };
        let over = match rule {
            Rule::Started => repo.rules.started,
            Rule::InReview => repo.rules.in_review,
            Rule::Done => repo.rules.done,
            Rule::ClosedUnmerged => repo.rules.closed_unmerged,
        };
        over.unwrap_or(global)
    }

    /// Whether a merge into `base_ref` completes tasks in `repo`: the configured patterns, or
    /// the repository's default branch when none are configured.
    #[must_use]
    pub fn done_branch_matches(&self, repo: &str, default_branch: &str, base_ref: &str) -> bool {
        match self.repos.get(&repo.to_ascii_lowercase()) {
            Some(r) if !r.done_branches.is_empty() => {
                r.done_branches.iter().any(|p| glob_match(p, base_ref))
            }
            _ => base_ref == default_branch,
        }
    }

    /// The Wrapt handle mapped to a GitHub login, if any.
    #[must_use]
    pub fn handle_for(&self, login: &str) -> Option<&str> {
        self.people
            .get(&login.to_ascii_lowercase())
            .map(String::as_str)
    }
}

/// `*` matches any run of characters (slashes included); everything else matches itself.
#[must_use]
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

impl SettingValue for GithubSettings {
    fn normalize(&mut self) {
        self.repos = std::mem::take(&mut self.repos)
            .into_iter()
            .map(|(key, mut repo)| {
                for pattern in &mut repo.done_branches {
                    *pattern = pattern.trim().to_owned();
                }
                (key.trim().to_ascii_lowercase(), repo)
            })
            .collect();
        self.people = std::mem::take(&mut self.people)
            .into_iter()
            .map(|(login, handle)| {
                (
                    login.trim().to_ascii_lowercase(),
                    handle.trim().to_ascii_lowercase(),
                )
            })
            .collect();
    }

    fn check(&self) -> Result<(), Vec<FieldError>> {
        let mut errors = Vec::new();
        // Messages never repeat the offending text; pointers name the entry by its key.
        for (key, repo) in &self.repos {
            let at = format!("/repos/{}", pointer_token(key));
            if !valid_repo(key) {
                errors.push(FieldError::new(
                    &at,
                    "invalid_repository",
                    "A repository key must be owner/name.",
                ));
            }
            if repo.done_branches.len() > MAX_PATTERNS {
                errors.push(FieldError::new(
                    format!("{at}/done_branches"),
                    "too_many_patterns",
                    format!("At most {MAX_PATTERNS} done-branch patterns per repository."),
                ));
            }
            if repo.done_branches.iter().any(String::is_empty) {
                errors.push(FieldError::new(
                    format!("{at}/done_branches"),
                    "empty_pattern",
                    "A done-branch pattern cannot be empty.",
                ));
            }
        }
        if self.people.len() > MAX_PEOPLE {
            errors.push(FieldError::new(
                "/people",
                "too_many_people",
                format!("At most {MAX_PEOPLE} people can be mapped."),
            ));
        }
        for (login, handle) in &self.people {
            if !valid_login(login) {
                errors.push(FieldError::new(
                    format!("/people/{}", pointer_token(login)),
                    "invalid_login",
                    "A GitHub login is letters, digits and hyphens.",
                ));
            }
            if !valid_handle(handle) {
                errors.push(FieldError::new(
                    format!("/people/{}", pointer_token(login)),
                    "invalid_handle",
                    "A handle is @ followed by lower-case letters, digits, dots, underscores or hyphens.",
                ));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        }
    }
}

fn pointer_token(key: &str) -> String {
    key.replace('~', "~0").replace('/', "~1")
}

fn valid_repo(key: &str) -> bool {
    let Some((owner, name)) = key.split_once('/') else {
        return false;
    };
    (1..=39).contains(&owner.len())
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && (1..=100).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn valid_login(login: &str) -> bool {
    (1..=39).contains(&login.len()) && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// The identity module's handle grammar: `@`, a lower-case letter or digit, then up to 38 of
/// `[a-z0-9._-]`.
fn valid_handle(handle: &str) -> bool {
    let Some(rest) = handle.strip_prefix('@') else {
        return false;
    };
    let mut chars = rest.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && rest.chars().count() <= HANDLE_MAX
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Registration: admin-only and hidden from clients.
#[must_use]
pub fn spec() -> SettingSpec {
    GITHUB
        .spec()
        .admin_only(true)
        .description(
            "GitHub status rules (started, in review, done, closed unmerged), done branches \
             per repository and the GitHub login to Wrapt handle mapping",
        )
        .build()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_runs_including_slashes() {
        assert!(glob_match("main", "main"));
        assert!(!glob_match("main", "main2"));
        assert!(glob_match("release/*", "release/1.2"));
        assert!(glob_match("release/*", "release/1/2"));
        assert!(!glob_match("release/*", "release"));
        assert!(glob_match("*", "anything"));
        assert!(glob_match("a*c*e", "abcde"));
        assert!(!glob_match("a*c*e", "abcdf"));
    }
}
