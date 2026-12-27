//! Pull-request URL parsing for manual links (plan D10, TSK-FR-53).
//!
//! Accepts `https://github.com/<owner>/<repo>/pull/<n>` (also `www.github.com`), with an optional
//! sub-page (`/files`, `/commits`, ...), query or fragment. Anything else is `invalid_url`.

use wrapt_tasks_api::TasksError;

/// A parsed pull-request address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PullRequestUrl {
    /// `owner/name`, as written.
    pub repository: String,
    /// The pull request number.
    pub number: u64,
}

fn valid_owner(owner: &str) -> bool {
    !owner.is_empty()
        && owner.len() <= 39
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

fn valid_repo(repo: &str) -> bool {
    !repo.is_empty()
        && repo.len() <= 100
        && repo != "."
        && repo != ".."
        && repo
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Parses a pull-request URL.
///
/// # Errors
/// [`TasksError::InvalidUrl`] for anything that is not a GitHub pull-request address.
pub fn parse(text: &str) -> Result<PullRequestUrl, TasksError> {
    let text = text.trim();
    let rest = text
        .strip_prefix("https://")
        .ok_or(TasksError::InvalidUrl)?;
    let rest = rest.split(['?', '#']).next().unwrap_or_default();
    let mut parts = rest.split('/');
    let host = parts.next().unwrap_or_default().to_ascii_lowercase();
    if host != "github.com" && host != "www.github.com" {
        return Err(TasksError::InvalidUrl);
    }
    let (Some(owner), Some(repo), Some("pull"), Some(number)) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TasksError::InvalidUrl);
    };
    if !valid_owner(owner) || !valid_repo(repo) {
        return Err(TasksError::InvalidUrl);
    }
    if number.is_empty()
        || number.len() > 9
        || !number.bytes().all(|b| b.is_ascii_digit())
        || number.starts_with('0')
    {
        return Err(TasksError::InvalidUrl);
    }
    let number = number.parse().map_err(|_| TasksError::InvalidUrl)?;
    Ok(PullRequestUrl {
        repository: format!("{owner}/{repo}"),
        number,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(text: &str) -> (String, u64) {
        let p = parse(text).unwrap();
        (p.repository, p.number)
    }

    #[test]
    fn the_plain_address_and_its_variants_parse() {
        let expected = ("acme-example/app".to_owned(), 418);
        for text in [
            "https://github.com/acme-example/app/pull/418",
            "https://www.github.com/acme-example/app/pull/418",
            "https://github.com/acme-example/app/pull/418/",
            "https://github.com/acme-example/app/pull/418/files",
            "https://github.com/acme-example/app/pull/418/commits/abc123",
            "https://github.com/acme-example/app/pull/418?diff=split",
            "https://github.com/acme-example/app/pull/418#discussion_r1",
            "  https://github.com/acme-example/app/pull/418  ",
            "https://GitHub.com/acme-example/app/pull/418",
        ] {
            assert_eq!(ok(text), expected, "{text}");
        }
    }

    #[test]
    fn dots_and_underscores_in_repository_names_are_kept() {
        assert_eq!(
            ok("https://github.com/acme-example/web_app.v2/pull/7"),
            ("acme-example/web_app.v2".to_owned(), 7)
        );
    }

    #[test]
    fn everything_else_is_an_invalid_url() {
        for text in [
            "",
            "T-205",
            "http://github.com/acme-example/app/pull/418",
            "https://gitlab.com/acme-example/app/pull/418",
            "https://github.com.evil.example/acme-example/app/pull/418",
            "https://evil.example/github.com/acme-example/app/pull/418",
            "https://github.com/acme-example/app/issues/418",
            "https://github.com/acme-example/app/pulls",
            "https://github.com/acme-example/app/pull/",
            "https://github.com/acme-example/app/pull/abc",
            "https://github.com/acme-example/app/pull/0",
            "https://github.com/acme-example/app/pull/-4",
            "https://github.com/acme-example/app/pull/99999999999",
            "https://github.com/acme-example/pull/418",
            "https://github.com//app/pull/418",
            "https://github.com/acme example/app/pull/418",
            "https://github.com/acme-example/../pull/418",
            "https://github.com/acme-example/app/tree/main",
        ] {
            assert_eq!(parse(text), Err(TasksError::InvalidUrl), "{text}");
        }
    }
}
