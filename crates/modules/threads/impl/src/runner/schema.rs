//! What a profile name, kind and capability set mean to the core.

use serde_json::Value;

/// The profile every existing sandbox is pinned to, and the one `--provider` alone yields.
pub const DEFAULT_PROFILE: &str = "default";

/// The kinds this release serves: `docker` (the `local` provider), `k8s` and `host` (OS4d, the
/// host-worktree runner; off unless the server's configuration file enables it).
pub const KINDS: &[&str] = &["docker", "k8s", "host"];

/// Whether `name` is a profile name: lowercase letters, digits and `-`, 1 to 40 characters,
/// starting with a letter (the table's CHECK, so a comma list of names is unambiguous).
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 40
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// Whether `kind` is one this release can serve.
#[must_use]
pub fn known_kind(kind: &str) -> bool {
    KINDS.contains(&kind)
}

/// `shared` when several threads of different people can reach each other's data through the
/// backend (a privileged VM or the host daemon runs Docker for the thread), else `isolated`.
/// Derived from the declared capabilities, never client-supplied.
#[must_use]
pub fn cross_thread_of(kind: &str, capabilities: &Value) -> &'static str {
    // A host runner shares the server's user and files whatever it declares (OS4d).
    if kind == "host" {
        return "shared";
    }
    match capabilities.get("docker_in_thread").and_then(Value::as_str) {
        Some("privileged-vm" | "host-daemon") => "shared",
        Some(_) => "isolated",
        // A runner that declares nothing: the `local` provider's default is a privileged VM.
        None if kind == "docker" => "shared",
        None => "isolated",
    }
}

/// Whether the change from `old` to `new` moves the Docker runtime of an existing profile (set,
/// changed or removed). That never happens, referenced or not: a profile name keeps its runtime,
/// so Sysbox cannot be dropped while the profile stays enabled.
#[must_use]
pub fn runtime_moved(kind: &str, old: &serde_json::Value, new: &serde_json::Value) -> bool {
    kind == "docker" && old.get("runtime") != new.get("runtime")
}

/// The config keys that decide which backend a profile points at. They cannot change while a
/// sandbox, workspace or snapshot references the profile.
#[must_use]
pub fn identity_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "docker" => &["host", "context", "socket", "runtime"],
        "k8s" => &["context", "namespace", "kubeconfig"],
        "host" => &["root"],
        _ => &[],
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn names_are_lowercase_words() {
        for ok in ["default", "lima", "k8s-prod", "a1"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in ["", "Default", "1a", "a,b", "a b", "-a", &"x".repeat(41)] {
            assert!(!valid_name(bad), "{bad}");
        }
    }

    #[test]
    fn cross_thread_follows_the_docker_mode() {
        assert_eq!(
            cross_thread_of("docker", &json!({"docker_in_thread": "privileged-vm"})),
            "shared"
        );
        assert_eq!(
            cross_thread_of("k8s", &json!({"docker_in_thread": "unprivileged"})),
            "isolated"
        );
        assert_eq!(cross_thread_of("docker", &json!({})), "shared");
        assert_eq!(cross_thread_of("k8s", &json!({})), "isolated");
        // The host runner is always shared, even when it declares nothing or `none`.
        assert_eq!(cross_thread_of("host", &json!({})), "shared");
        assert_eq!(
            cross_thread_of("host", &json!({"docker_in_thread": "none"})),
            "shared"
        );
        assert_eq!(identity_keys("host"), ["root"]);
        assert_eq!(
            identity_keys("docker"),
            ["host", "context", "socket", "runtime"]
        );
        assert!(known_kind("host"));
    }
}
