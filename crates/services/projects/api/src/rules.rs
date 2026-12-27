//! The pure rules of the registry: slug shape, the reserved list, currency and resource shapes.

use wrapt_core::FieldError;

/// Words a project slug may not be (ADR-0112 "URLs and navigation"): shell routes, platform
/// paths and every module's base path, so a project can never shadow a route.
pub const RESERVED_SLUGS: &[&str] = &[
    "ab",
    "all",
    "admin",
    "ai",
    "analytics",
    "api",
    "assets",
    "auth",
    "boards",
    "bootstrap",
    "campaigns",
    "comments",
    "console",
    "crm",
    "dashboards",
    "docs",
    "experiments",
    "files",
    "health",
    "home",
    "inbox",
    "integrations",
    "invite",
    "join",
    "loops",
    "login",
    "logout",
    "mail",
    "mcp",
    "meetings",
    "new",
    "notes",
    "notifications",
    "onboarding",
    "outreach",
    "plugins",
    "product",
    "projects",
    "r",
    "realtime",
    "reset",
    "review",
    "revenue",
    "search",
    "settings",
    "setup",
    "signup",
    "static",
    "tasks",
    "threads",
    "ws",
    "web",
    "welcome",
    "www",
];

/// Whether `slug` has the shape `^[a-z][a-z0-9-]{1,39}$`.
#[must_use]
pub fn slug_shape_ok(slug: &str) -> bool {
    let b = slug.as_bytes();
    (2..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'-')
}

/// Whether `slug` is on the reserved list.
#[must_use]
pub fn slug_reserved(slug: &str) -> bool {
    RESERVED_SLUGS.contains(&slug)
}

/// Checks a slug; the pointer names the request field.
///
/// # Errors
/// A field error for a bad shape or a reserved word.
pub fn check_slug(slug: &str, pointer: &str) -> Result<(), FieldError> {
    if !slug_shape_ok(slug) {
        return Err(FieldError::new(
            pointer,
            "invalid_slug",
            "a slug is 2 to 40 characters: a lowercase letter, then lowercase letters, digits or hyphens",
        ));
    }
    if slug_reserved(slug) {
        return Err(FieldError::new(
            pointer,
            "reserved_slug",
            "this word is reserved for a route of the application",
        ));
    }
    Ok(())
}

/// Whether `currency` is three ASCII capitals.
#[must_use]
pub fn currency_ok(currency: &str) -> bool {
    currency.len() == 3 && currency.bytes().all(|c| c.is_ascii_uppercase())
}

/// Checks a project name: 1 to 120 characters after trimming, no control characters.
///
/// # Errors
/// A field error.
pub fn check_name(name: &str, pointer: &str) -> Result<(), FieldError> {
    let n = name.trim().chars().count();
    if n == 0 || n > 120 || name.chars().any(char::is_control) {
        return Err(FieldError::new(
            pointer,
            "invalid_name",
            "a name is 1 to 120 characters without control characters",
        ));
    }
    Ok(())
}

/// Whether `kind` matches `^[a-z][a-z0-9_]{1,39}$`.
#[must_use]
pub fn resource_kind_ok(kind: &str) -> bool {
    let b = kind.as_bytes();
    (2..=40).contains(&b.len())
        && b[0].is_ascii_lowercase()
        && b.iter()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || *c == b'_')
}

/// Whether `id` is a GitHub `owner/name`: an owner of 1 to 39 letters, digits and single hyphens
/// (no leading or trailing hyphen), a name of 1 to 100 letters, digits, `.`, `_` and `-`, and not
/// `.` or `..`.
#[must_use]
pub fn github_repo_ok(id: &str) -> bool {
    let Some((owner, name)) = id.split_once('/') else {
        return false;
    };
    let owner_ok = (1..=39).contains(&owner.len())
        && owner
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
        && !owner.starts_with('-')
        && !owner.ends_with('-')
        && !owner.contains("--");
    let name_ok = (1..=100).contains(&name.len())
        && name != "."
        && name != ".."
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'));
    owner_ok && name_ok
}

/// Whether `branch` is a plausible git branch name: 1 to 255 characters, no whitespace, control
/// characters or `~^:?*[\\`, no `..`, `//` or `@{`, no leading `-` or `/`, no trailing `/` or `.`,
/// no segment starting with `.` or ending with `.lock`.
#[must_use]
pub fn branch_name_ok(branch: &str) -> bool {
    if branch.is_empty()
        || branch.len() > 255
        || branch.starts_with(['-', '/'])
        || branch.ends_with(['/', '.'])
        || branch.contains("..")
        || branch.contains("//")
        || branch.contains("@{")
        || branch == "@"
    {
        return false;
    }
    if branch
        .chars()
        .any(|c| c.is_whitespace() || c.is_control() || "~^:?*[\\".contains(c))
    {
        return false;
    }
    branch
        .split('/')
        .all(|seg| !seg.starts_with('.') && !seg.ends_with(".lock"))
}

/// Resource kinds that only one project may bind for a given external id (revenue would count a
/// Stripe account twice); every other kind may be shared. The database enforces it with the
/// partial unique index `resource_binding_exclusive_key`: keep the two lists equal.
pub const EXCLUSIVE_RESOURCE_KINDS: &[&str] = &["stripe_account"];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repo_and_branch_shapes() {
        for ok in ["acme/web", "a/b", "acme-co/web.app_2", "A1/x"] {
            assert!(github_repo_ok(ok), "{ok}");
        }
        for bad in [
            "acme", "acme/", "/web", "a/b/c", "-a/b", "a-/b", "a--b/c", "a/..", "a b/c",
        ] {
            assert!(!github_repo_ok(bad), "{bad}");
        }
        for ok in ["main", "release/1.x", "feat-1", "a_b"] {
            assert!(branch_name_ok(ok), "{ok}");
        }
        for bad in [
            "", "-x", "/x", "x/", "a..b", "a b", "a//b", ".x", "a/.b", "x.lock", "a:b", "x.",
        ] {
            assert!(!branch_name_ok(bad), "{bad}");
        }
    }

    #[test]
    fn slug_shape() {
        for ok in ["ab", "halcyon", "a1-b2", "default"] {
            assert!(slug_shape_ok(ok), "{ok}");
        }
        let long = format!("a{}", "b".repeat(40));
        for bad in ["", "a", "1ab", "-ab", "Ab", "a_b", "a b", long.as_str()] {
            assert!(!slug_shape_ok(bad), "{bad}");
        }
        assert!(slug_shape_ok(&format!("a{}", "b".repeat(39))));
    }

    #[test]
    fn reserved_words_cover_shell_routes_and_modules() {
        for w in [
            "inbox", "review", "search", "r", "settings", "admin", "join", "invite", "welcome",
            "mcp", "api", "auth", "login", "assets", "projects", "tasks", "notes", "crm", "setup",
            "signup", "reset", "plugins",
        ] {
            assert!(slug_reserved(w), "{w}");
        }
        assert!(slug_reserved("all"), "all selects every project");
        assert!(check_slug("halcyon", "/slug").is_ok());
        assert_eq!(
            check_slug("inbox", "/slug").unwrap_err().code,
            "reserved_slug"
        );
        assert_eq!(check_slug("X", "/slug").unwrap_err().code, "invalid_slug");
    }

    #[test]
    fn currency_and_names() {
        assert!(currency_ok("USD") && currency_ok("EUR"));
        assert!(!currency_ok("usd") && !currency_ok("US") && !currency_ok("USDD"));
        assert!(check_name("Halcyon", "/name").is_ok());
        assert!(check_name("   ", "/name").is_err());
        assert!(check_name(&"x".repeat(121), "/name").is_err());
        assert!(resource_kind_ok("github_repo") && !resource_kind_ok("GitHub"));
    }
}
