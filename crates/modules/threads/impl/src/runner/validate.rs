//! What an administrator may put in a profile (OS4b G4, ADR-0117 section 5, ADR-0018).
//!
//! The per-kind schemas list exactly the keys `crates/sandbox/sandbox/src/runner/build.rs`
//! accepts, so a profile the API takes is a profile the control plane can build. A secret never
//! travels in a profile: `config` holds non-secret settings, and `secret_refs` holds the *name* of
//! where the control plane finds the secret (`env:NAME`, `file:NAME`, `store:NAME`). Anything that looks like an
//! inline secret is refused with `422`, and no message here repeats a submitted value.

use serde_json::{Map, Value};
use wrapt_core::FieldError;
use wrapt_threads_api::ThreadsError;

/// How a config value is typed.
#[derive(Clone, Copy)]
enum Ty {
    Text,
    Count,
    Choice(&'static [&'static str]),
}

const COMMON: &[(&str, Ty)] = &[
    ("max_running", Ty::Count),
    ("thread_memory_cap_mib", Ty::Count),
    ("thread_cpu_cap", Ty::Count),
    ("zone", Ty::Text),
    ("image_repository", Ty::Text),
];

const DOCKER: &[(&str, Ty)] = &[
    ("host", Ty::Text),
    ("socket", Ty::Text),
    ("plane", Ty::Text),
    ("guest_core_host", Ty::Text),
    // The core address guests are given, independent of the controller's own upstream: a
    // paired machine hands guests its forward address (OV4b, plan D9).
    ("guest_core_url", Ty::Text),
    ("runtime", Ty::Choice(&["sysbox"])),
];

const K8S: &[(&str, Ty)] = &[
    ("image_stable", Ty::Text),
    ("image_canary", Ty::Text),
    ("namespace", Ty::Text),
    ("context", Ty::Text),
    ("kubeconfig", Ty::Text),
    ("runtime", Ty::Choice(&["sysbox", "kata"])),
    ("storage_class", Ty::Text),
    ("snapshot_class", Ty::Text),
    ("service_account", Ty::Text),
    // The address the thread pods dial (the runner agent's forward service, OV4d D6).
    ("guest_core_url", Ty::Text),
    ("label_domain", Ty::Text),
    ("node_selector", Ty::Text),
    ("tolerations", Ty::Text),
];

/// The host runner's settings (OS4d). No `enabled` (the server's configuration file decides) and
/// no credential: the runner holds none of its own.
const HOST: &[(&str, Ty)] = &[("root", Ty::Text), ("toolchain_dir", Ty::Text)];

/// The settings of a kind that may be given as a secret reference.
#[must_use]
pub fn secret_keys(kind: &str) -> &'static [&'static str] {
    match kind {
        "docker" => &["host"],
        "k8s" => &["kubeconfig"],
        // The host runner's repository credential (OS4b-4): normally `store:repo_token`.
        "host" => &["repo_token"],
        _ => &[],
    }
}

fn invalid(pointer: String, message: impl Into<String>) -> ThreadsError {
    ThreadsError::Invalid(vec![FieldError::new(
        pointer,
        "invalid_value",
        message.into(),
    )])
}

/// A key that names a secret, whatever its value: the profile has no such setting.
fn secret_named(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    [
        "secret",
        "token",
        "password",
        "passwd",
        "credential",
        "private",
        "api_key",
        "apikey",
    ]
    .iter()
    .any(|w| k.contains(w))
}

/// A text value that looks like a secret or a document of secrets.
fn secret_valued(value: &str) -> bool {
    let v = value.trim();
    let lower = v.to_ascii_lowercase();
    v.contains('\n')
        || v.contains("-----BEGIN")
        || lower.contains("apiversion:")
        || lower.contains("client-key-data")
        || lower.contains("client-certificate-data")
        || [
            "sk-",
            "ghp_",
            "gho_",
            "github_pat_",
            "xoxb-",
            "xoxp-",
            "eyj",
            "akia",
        ]
        .iter()
        .any(|p| lower.starts_with(p))
}

/// A URL that carries a user and a password (`scheme://user:pass@host`).
fn credentials_in_url(value: &str) -> bool {
    let Some((_, rest)) = value.split_once("://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    authority
        .rsplit_once('@')
        .is_some_and(|(userinfo, _)| userinfo.contains(':'))
}

fn object<'a>(value: &'a Value, pointer: &str) -> Result<&'a Map<String, Value>, ThreadsError> {
    static EMPTY: std::sync::LazyLock<Map<String, Value>> = std::sync::LazyLock::new(Map::new);
    match value {
        Value::Null => Ok(&EMPTY),
        Value::Object(map) => Ok(map),
        _ => Err(invalid(pointer.to_owned(), "Use a JSON object.")),
    }
}

/// Validates a profile's `config` and `secret_refs` for its kind.
///
/// `require` demands the settings a kind cannot run without (create and the result of a patch).
///
/// # Errors
/// `Invalid` naming the field; the message never repeats a submitted value.
pub fn validate(
    kind: &str,
    config: &Value,
    secret_refs: &Value,
    require: bool,
) -> Result<(), ThreadsError> {
    let allowed: Vec<(&str, Ty)> = match kind {
        "docker" => DOCKER.iter().chain(COMMON).copied().collect(),
        "k8s" => K8S.iter().chain(COMMON).copied().collect(),
        "host" => HOST.to_vec(),
        _ => return Err(unsupported_kind()),
    };
    let config = object(config, "/config")?;
    for (key, value) in config {
        let pointer = format!("/config/{key}");
        if secret_named(key) {
            return Err(invalid(
                pointer,
                "A secret is not a setting: give a reference name in secret_refs instead.",
            ));
        }
        let Some((_, ty)) = allowed.iter().find(|(k, _)| k == key) else {
            return Err(invalid(pointer, "This kind has no such setting."));
        };
        match (ty, value) {
            (Ty::Text, Value::String(s)) => {
                if s.is_empty() || s.len() > 512 {
                    return Err(invalid(pointer, "Use 1 to 512 characters."));
                }
                if secret_valued(s) || credentials_in_url(s) {
                    return Err(invalid(
                        pointer,
                        "This looks like a secret; give a reference name in secret_refs instead.",
                    ));
                }
            }
            (Ty::Count, Value::Number(n)) if n.as_u64().is_some_and(|n| n >= 1) => {}
            (Ty::Choice(options), Value::String(s)) if options.contains(&s.as_str()) => {}
            (Ty::Count, _) => {
                return Err(invalid(pointer, "Use a positive whole number."));
            }
            (Ty::Choice(options), _) => {
                return Err(invalid(
                    pointer,
                    format!("Use one of: {}.", options.join(", ")),
                ));
            }
            (Ty::Text, _) => return Err(invalid(pointer, "Use a text value.")),
        }
    }

    let refs = object(secret_refs, "/secret_refs")?;
    for (key, value) in refs {
        let pointer = format!("/secret_refs/{key}");
        if !secret_keys(kind).contains(&key.as_str()) {
            return Err(invalid(
                pointer,
                "This kind takes no secret reference of this name.",
            ));
        }
        let Some(reference) = value.as_str() else {
            return Err(invalid(
                pointer,
                "Use a reference such as env:NAME, file:NAME or store:NAME.",
            ));
        };
        if !valid_reference(reference) {
            return Err(invalid(
                pointer,
                "Use a reference name: env:NAME (letters, digits and _), file:NAME (a relative path) or store:NAME (a secret set through the admin API). A secret value is refused.",
            ));
        }
    }

    if require {
        let has = |key: &str| config.contains_key(key);
        match kind {
            "docker" if !(has("host") || has("socket") || refs.contains_key("host")) => {
                return Err(invalid(
                    "/config/host".to_owned(),
                    "A docker profile needs host, socket or a host reference.",
                ));
            }
            "k8s" if !has("image_stable") => {
                return Err(invalid(
                    "/config/image_stable".to_owned(),
                    "A k8s profile needs a pinned image_stable.",
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

/// `env:NAME`, `file:NAME` or `store:NAME`, where NAME is a plain identifier, a relative path of
/// safe characters, or a runner secret name (`[a-z0-9_-]`, up to 64). A bare value is not accepted here: an inline secret must not pass as a name.
#[must_use]
pub fn valid_reference(reference: &str) -> bool {
    match reference.split_once(':') {
        Some(("env", name)) => {
            !name.is_empty()
                && name.len() <= 128
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                && !name.starts_with(|c: char| c.is_ascii_digit())
        }
        Some(("file", name)) => {
            !name.is_empty()
                && name.len() <= 200
                && !name.starts_with('/')
                && name
                    .split('/')
                    .all(|part| !part.is_empty() && part != "." && part != "..")
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '/'))
        }
        Some(("store", name)) => wrapt_integrations_api::valid_runner_secret_name(name),
        _ => false,
    }
}

/// The 422 for a kind this release does not serve.
#[must_use]
pub fn unsupported_kind() -> ThreadsError {
    invalid(
        "/kind".to_owned(),
        "This kind is not available in this release; use docker, k8s or host.",
    )
}

/// A JSON merge patch (RFC 7396) of two objects, one level deep: members are set, a `null`
/// member removes the key.
#[must_use]
pub fn merge(base: &Value, patch: &Value) -> Value {
    let mut out = base.as_object().cloned().unwrap_or_default();
    if let Some(patch) = patch.as_object() {
        for (key, value) in patch {
            if value.is_null() {
                out.remove(key);
            } else {
                out.insert(key.clone(), value.clone());
            }
        }
    }
    Value::Object(out)
}

/// The settings of a kind whose change moves the backend a profile points at (config keys and
/// secret references), for the identity guard.
#[must_use]
pub fn identity_secret_keys(kind: &str) -> &'static [&'static str] {
    secret_keys(kind)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn references_are_names_never_values() {
        for ok in ["env:LIMA_HOST", "file:prod.kubeconfig", "file:a/b-c_d.yaml"] {
            assert!(valid_reference(ok), "{ok}");
        }
        for bad in [
            "",
            "sk-ant-oat01-x",
            "LIMA_HOST",
            "env:",
            "env:1X",
            "env:a-b",
            "file:/etc/passwd",
            "file:../x",
            "file:a/../b",
            "http://x",
            "env:ghp_xxx yyy",
        ] {
            assert!(!valid_reference(bad), "{bad}");
        }
    }

    #[test]
    fn store_references_are_secret_names() {
        for ok in [
            "store:repo_token",
            "store:a",
            "store:1key-x",
            &format!("store:{}", "a".repeat(64)),
        ] {
            assert!(valid_reference(ok), "{ok}");
        }
        for bad in [
            "store:",
            "store:_a",
            "store:-a",
            "store:Key",
            "store:a.b",
            "store:a/b",
            "store:a b",
            "store:sk-ant-AAA",
            &format!("store:{}", "a".repeat(65)),
            "Store:a",
            "store",
        ] {
            assert!(!valid_reference(bad), "{bad}");
        }
        // env: and file: behave as before.
        assert!(valid_reference("env:A_B") && valid_reference("file:a/b.yaml"));
        assert!(!valid_reference("env:a-b") && !valid_reference("file:../x"));
    }

    #[test]
    fn a_host_profile_may_reference_its_repo_token() {
        assert_eq!(secret_keys("host"), ["repo_token"]);
        assert_eq!(secret_keys("docker"), ["host"]);
        assert_eq!(secret_keys("k8s"), ["kubeconfig"]);
        for r in ["store:repo_token", "env:REPO_TOKEN", "file:repo.token"] {
            assert!(
                validate("host", &json!({}), &json!({"repo_token": r}), true).is_ok(),
                "{r}"
            );
        }
        assert!(validate("host", &json!({}), &json!({"repo_token": "ghp_abc"}), true).is_err());
        assert!(validate("host", &json!({}), &json!({"other": "store:x"}), true).is_err());
        assert!(
            validate(
                "docker",
                &json!({}),
                &json!({"host": "store:lima_host"}),
                true
            )
            .is_ok()
        );
        let e = validate("docker", &json!({}), &json!({"host": "ghp_abc"}), true).unwrap_err();
        let text = format!("{e:?}");
        assert!(
            text.contains("store:NAME") && !text.contains("ghp_abc"),
            "{text}"
        );
    }

    #[test]
    fn a_docker_runtime_is_sysbox_or_nothing() {
        let docker = |runtime: serde_json::Value| {
            validate(
                "docker",
                &json!({"host": "unix:///x.sock", "runtime": runtime}),
                &json!({}),
                true,
            )
        };
        assert!(docker(json!("sysbox")).is_ok());
        assert!(docker(json!("kata")).is_err());
        assert!(docker(json!("x")).is_err());
        assert!(docker(json!(true)).is_err());
        // The k8s setting keeps both values.
        for runtime in ["sysbox", "kata"] {
            assert!(
                validate(
                    "k8s",
                    &json!({"image_stable": "i:1", "runtime": runtime}),
                    &json!({}),
                    true
                )
                .is_ok()
            );
        }
    }

    #[test]
    fn config_follows_the_kind_schema() {
        assert!(
            validate(
                "docker",
                &json!({"host": "unix:///x.sock", "zone": "a"}),
                &json!({}),
                true
            )
            .is_ok()
        );
        assert!(validate("docker", &json!({}), &json!({"host": "env:H"}), true).is_ok());
        assert!(validate("docker", &json!({}), &json!({}), true).is_err());
        assert!(validate("docker", &json!({"image_stable": "x"}), &json!({}), false).is_err());
        assert!(
            validate(
                "k8s",
                &json!({"image_stable": "i:1", "runtime": "kata"}),
                &json!({}),
                true
            )
            .is_ok()
        );
        assert!(
            validate(
                "k8s",
                &json!({"image_stable": "i:1", "runtime": "x"}),
                &json!({}),
                true
            )
            .is_err()
        );
        assert!(
            validate(
                "k8s",
                &json!({"max_running": 0, "image_stable": "i"}),
                &json!({}),
                true
            )
            .is_err()
        );
        assert!(
            validate(
                "k8s",
                &json!({"image_stable": "i:1", "label_domain": "sandbox.example"}),
                &json!({}),
                true
            )
            .is_ok()
        );
        assert!(
            validate(
                "docker",
                &json!({"host": "unix:///x.sock", "label_domain": "sandbox.example"}),
                &json!({}),
                true
            )
            .is_err()
        );
        // OS4d: `host` allows `root` and `toolchain_dir` only. It has no `enabled` key (the
        // server file is the only switch), no credentials and no unknown keys.
        assert!(validate("host", &json!({}), &json!({}), true).is_ok());
        assert!(
            validate(
                "host",
                &json!({"root": "/srv/wp", "toolchain_dir": "/srv/tc"}),
                &json!({}),
                true
            )
            .is_ok()
        );
        assert!(validate("host", &json!({"enabled": true}), &json!({}), true).is_err());
        assert!(validate("host", &json!({"api_key": "x"}), &json!({}), true).is_err());
    }

    #[test]
    fn secret_looking_input_is_refused_without_echo() {
        let bad = [
            json!({"host": "ssh://root:pw@lima.example"}),
            json!({"host": "sk-ant-x"}),
            json!({"api_key": "x"}),
        ];
        for config in bad {
            let e = validate("docker", &config, &json!({}), false).unwrap_err();
            let text = format!("{e:?}");
            assert!(!text.contains("pw@") && !text.contains("sk-ant"), "{text}");
        }
    }

    #[test]
    fn merge_sets_and_removes() {
        assert_eq!(
            merge(&json!({"a": 1, "b": 2}), &json!({"b": null, "c": 3})),
            json!({"a": 1, "c": 3})
        );
    }
}
