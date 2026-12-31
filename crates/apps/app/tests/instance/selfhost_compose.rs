//! The self-host Compose file and its example (OS3d, ADR-0116): the settings the `server`
//! service passes are accepted by the real `selfhost` configuration loader, and static checks of
//! the file. No database and no Docker.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use wrapt_app::config::AppConfig;
use wrapt_config::Loader;

/// 32 fictional bytes as base64 (`0..32`).
const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..")
}

fn compose() -> String {
    std::fs::read_to_string(root().join("compose.selfhost.yaml")).unwrap()
}

fn example() -> String {
    std::fs::read_to_string(root().join(".env.selfhost.example")).unwrap()
}

/// `KEY=value` lines of an env file (comments and blanks skipped).
fn parse_env(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(k, v)| (k.trim().to_owned(), dotenv_value(v.trim())))
        .collect()
}

/// What Docker Compose (2.35 or newer) makes of a dotenv value: a double-quoted value loses its
/// quotes and `\n` becomes a newline.
fn dotenv_value(raw: &str) -> String {
    match raw.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(inner) => inner.replace("\\n", "\n"),
        None => raw.to_owned(),
    }
}

/// The example with generated-sample secrets filled in, as `wrapt server up` would write them.
fn sample_env() -> BTreeMap<String, String> {
    let mut env = parse_env(&example());
    env.insert("WRAPT_PG_PASSWORD".into(), "0123456789abcdef".into());
    env.insert("WRAPT_PG_APP_PASSWORD".into(), "fedcba9876543210".into());
    env.insert(
        "WRAPT_PG_MIGRATOR_PASSWORD".into(),
        "0f1e2d3c4b5a6978".into(),
    );
    env.insert("WRAPT__PRIVACY__PEPPER".into(), KEY.into());
    env.insert("WRAPT__IDENTITY__PROVIDER_SECRET_KEY".into(), KEY.into());
    env.insert("WRAPT_VERSION".into(), "0.1.0".into());
    for key in all_keys() {
        env.insert(key.into(), generated_shape(key));
    }
    env
}

/// The feature keys `wrapt server up` generates, in the table's order.
const KEYS: [&str; 6] = [
    "WRAPT__REVENUE__ARCHIVE__MASTER_KEY",
    "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
    "WRAPT__THREADS__SEAT_KEY",
    "WRAPT__FILES__MEDIA__GRANT_KEY",
    "WRAPT__ANALYTICS__EMAIL_PEPPER",
    "WRAPT__RELOCATION__SEAL_KEY",
];
/// The last: an Ed25519 key in PKCS#8 PEM, stored in `.env` as a quoted one-line value.
const SIGNING_KEY: &str = "WRAPT__IDENTITY__TICKETS__SIGNING_KEY";

fn all_keys() -> Vec<&'static str> {
    let mut keys = KEYS.to_vec();
    keys.push(SIGNING_KEY);
    keys
}

/// A value of exactly the shape `wrapt server up` generates for `key`, as Compose reads it from
/// `.env` (the CLI tests check that the CLI makes this shape).
fn generated_shape(key: &str) -> String {
    use ed25519_dalek::pkcs8::EncodePrivateKey as _;
    match key {
        SIGNING_KEY => ed25519_dalek::SigningKey::from_bytes(&[7; 32])
            .to_pkcs8_pem(Default::default())
            .unwrap()
            .to_string(),
        "WRAPT__FILES__MEDIA__GRANT_KEY" => "0123456789abcdef".repeat(4), // gitleaks:allow
        _ => KEY.to_owned(),
    }
}

/// Compose interpolation of `${VAR}`, `${VAR:-default}` and `${VAR:?message}`, nested to any depth
/// (the Compose files read Wrapt, then Workplace, then Harness names); `Err` carries the message
/// of an unset required variable.
fn interpolate(text: &str, env: &BTreeMap<String, String>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find("${") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let mut depth = 1;
        let mut end = None;
        for (i, c) in after.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = Some(i);
                        break;
                    }
                }
                _ => {}
            }
        }
        let end = end.expect("closed ${");
        let inner = &after[..end];
        let (name, op, arg) = if let Some((n, a)) = inner.split_once(":-") {
            (n, ":-", a)
        } else if let Some((n, a)) = inner.split_once(":?") {
            (n, ":?", a)
        } else {
            (inner, "", "")
        };
        let value = env.get(name).filter(|v| !v.is_empty());
        match (value, op) {
            (Some(v), _) => out.push_str(v),
            (None, ":-") => out.push_str(&interpolate(arg, env)?),
            (None, ":?") => return Err(format!("{name}: {arg}")),
            (None, _) => {}
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

const DB_LOGIN_PASSWORDS: [&str; 2] = ["WRAPT_PG_APP_PASSWORD", "WRAPT_PG_MIGRATOR_PASSWORD"];

/// The content of a top-level `configs:` entry, with Compose's `$$` unescaped to `$`.
fn config_content(name: &str) -> String {
    let compose = compose();
    let after = compose
        .split(&format!("\n  {name}:\n    content: |\n"))
        .nth(1)
        .unwrap_or_else(|| panic!("config {name}"));
    let mut out = String::new();
    for line in after
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("      "))
    {
        out.push_str(line.strip_prefix("      ").unwrap_or(""));
        out.push('\n');
    }
    out.replace("$$", "$")
}

/// The lines of a top-level service block.
fn service(name: &str) -> Vec<String> {
    let text = compose();
    let mut lines = text.lines();
    let header = format!("  {name}:");
    lines
        .by_ref()
        .find(|l| l.trim_end() == header)
        .unwrap_or_else(|| panic!("service {name}"));
    lines
        .take_while(|l| l.is_empty() || l.starts_with("    ") || l.trim_start().starts_with('#'))
        .map(str::to_owned)
        .collect()
}

/// The raw `KEY: value` pairs of the `environment:` block of a service.
fn environment_of(name: &str) -> Vec<(String, String)> {
    let block = service(name);
    let mut inside = false;
    let mut pairs = Vec::new();
    for line in block {
        if line.trim_end() == "    environment:" {
            inside = true;
            continue;
        }
        if inside {
            if !line.starts_with("      ") {
                if line.trim().is_empty() || line.trim_start().starts_with('#') {
                    continue;
                }
                break;
            }
            if line.trim_start().starts_with('#') {
                continue;
            }
            let (k, v) = line.trim().split_once(": ").expect("KEY: value");
            pairs.push((k.to_owned(), v.trim().trim_matches('"').to_owned()));
        }
    }
    assert!(!pairs.is_empty(), "no environment in {name}");
    pairs
}

/// The server's environment with the variables substituted.
fn server_env(env: &BTreeMap<String, String>) -> HashMap<String, String> {
    environment_of("server")
        .into_iter()
        .map(|(k, v)| (k, interpolate(&v, env).unwrap()))
        .collect()
}

fn load(vars: HashMap<String, String>) -> Result<AppConfig, wrapt_config::ConfigError> {
    AppConfig::load(&Loader::new().dir(root().join("config")).environment(vars))
}

#[test]
fn the_server_settings_load_in_the_selfhost_profile_with_nothing_else_set() {
    let vars = server_env(&sample_env());
    assert_eq!(vars.get("WRAPT_ENV").map(String::as_str), Some("selfhost"));
    let config = load(vars).unwrap();
    assert!(config.is_selfhost());
    assert!(config.server.auto_migrate);
}

#[test]
fn documented_optional_settings_are_accepted_and_mail_is_off_without_them() {
    let none = load(server_env(&sample_env())).unwrap();
    let mail = serde_json::to_value(&none).unwrap();
    assert_eq!(mail["mail"]["transport"], "disabled", "{mail}");

    let mut vars = server_env(&sample_env());
    for (k, v) in [
        ("WRAPT__MAIL__TRANSPORT", "smtp"),
        ("WRAPT__MAIL__FROM", "Wrapt <no-reply@wrapt.example>"),
        ("WRAPT__MAIL__SMTP__HOST", "smtp.example"),
        ("WRAPT__MAIL__SMTP__PORT", "587"),
        ("WRAPT__IDENTITY__GOOGLE__CLIENT_ID", "client-id.example"),
        (
            "WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET",
            "client-secret-example",
        ),
        ("WRAPT__CLICKHOUSE__URL", "http://clickhouse:8123"),
        ("WRAPT__CLICKHOUSE__USER", "wrapt"),
        ("WRAPT__CLICKHOUSE__PASSWORD", "ch-password-example"),
    ] {
        vars.insert(k.into(), v.into());
    }
    let config = load(vars).unwrap();
    let json = serde_json::to_value(&config).unwrap();
    assert_eq!(json["mail"]["transport"], "smtp", "{json}");
}

#[test]
fn the_files_backend_can_be_switched_to_s3_from_env_and_extra_env() {
    let local = serde_json::to_value(load(server_env(&sample_env())).unwrap()).unwrap();
    assert_eq!(local["files"]["backend"], "local", "{local}");

    let mut env = sample_env();
    env.insert("WRAPT_FILES_BACKEND".into(), "s3".into());
    let mut vars = server_env(&env);
    for (k, v) in [
        ("WRAPT__FILES__S3__ENDPOINT", "https://s3.example"),
        ("WRAPT__FILES__S3__REGION", "eu-example-1"),
        ("WRAPT__FILES__S3__ACCESS_KEY_ID", "AKEXAMPLE0000000000"),
        (
            "WRAPT__FILES__S3__SECRET_ACCESS_KEY",
            "secret-access-key-example-000000000000",
        ),
    ] {
        vars.insert(k.into(), v.into());
    }
    let json = serde_json::to_value(load(vars).unwrap()).unwrap();
    assert_eq!(json["files"]["backend"], "s3", "{json}");
}

/// The same environment with every `WRAPT` name renamed to the older generation.
fn with_older_names(env: &BTreeMap<String, String>, older: &str) -> BTreeMap<String, String> {
    env.iter()
        .map(|(k, v)| (k.replacen("WRAPT", older, 1), v.clone()))
        .collect()
}

#[test]
fn no_nested_default_requires_a_value_in_either_compose_file() {
    // Older Compose versions evaluate a nested default eagerly, so `${WRAPT_X:-${WORKPLACE_X:?msg}}`
    // fails even when WRAPT_X is set: a `:?` can never sit inside a default.
    for name in ["compose.selfhost.yaml", "compose.yaml"] {
        let text = std::fs::read_to_string(root().join(name)).unwrap();
        for line in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
            assert!(!line.contains(":?"), "{name}: a required value in {line}");
        }
    }
}

#[test]
fn the_server_environment_resolves_from_only_the_wrapt_or_only_the_workplace_names() {
    for older in [None, Some("WORKPLACE")] {
        let env = match older {
            None => sample_env(),
            Some(o) => with_older_names(&sample_env(), o),
        };
        for service in ["server", "migrate", "postgres"] {
            for (key, v) in environment_of(service) {
                let value = interpolate(&v, &env)
                    .unwrap_or_else(|m| panic!("{service} {key} with {older:?}: {m}"));
                if key == "POSTGRES_PASSWORD" || key == "WRAPT__PRIVACY__PEPPER" {
                    assert!(!value.is_empty(), "{service} {key} with {older:?}");
                }
            }
        }
    }
}

#[test]
fn the_server_passes_every_feature_key_and_each_one_passes_its_validator() {
    use ed25519_dalek::pkcs8::DecodePrivateKey as _;
    let env = sample_env();
    let vars = server_env(&env);
    for key in all_keys() {
        assert_eq!(
            vars.get(key).map(String::as_str),
            Some(env[key].as_str()),
            "{key}"
        );
    }
    let config = load(vars).unwrap();
    let json = serde_json::to_value(&config).unwrap();
    // Secrets serialize redacted; "set" is what the app saw.
    assert_eq!(
        json["revenue"]["archive"]["master_key"], "[redacted]",
        "{json}"
    );
    assert_eq!(json["analytics"]["email_pepper"], "[redacted]", "{json}");
    // Threads: validated at load, and the bytes decode.
    assert!(config.threads.seat_key_bytes().unwrap().is_some());
    // Integrations: the master key decodes to exactly 32 bytes, and the report has no field.
    assert!(config.integrations.master_key().is_some());
    assert!(config.integrations.check().is_empty());
    // Files: the playback grant key passed `check_grant_key` at load.
    let files = config.files.as_ref().expect("the local files backend");
    assert!(files.media.grant_key.is_some());
    // Identity: a PKCS#8 PEM Ed25519 key, after Compose unquoted it.
    let pem = config
        .identity
        .tickets
        .signing_key
        .as_ref()
        .unwrap()
        .expose();
    assert!(pem.starts_with("-----BEGIN PRIVATE KEY-----\n"), "{pem:?}");
    assert!(ed25519_dalek::SigningKey::from_pkcs8_pem(pem).is_ok());
    // Relocation: the seal key decodes, never prints, and the image's Postgres tools are set.
    assert_eq!(json["relocation"]["seal_key"], "[redacted]", "{json}");
    assert!(config.relocation.seal_key_required("selfhost").is_ok());
    assert_eq!(
        config.relocation.pg_bin_dir.as_deref(),
        Some(std::path::Path::new("/usr/lib/postgresql/17/bin"))
    );
}

#[test]
fn the_validators_of_the_table_formats_really_bite() {
    for key in [
        "WRAPT__THREADS__SEAT_KEY",
        "WRAPT__FILES__MEDIA__GRANT_KEY",
        "WRAPT__RELOCATION__SEAL_KEY",
    ] {
        let mut env = sample_env();
        env.insert(key.into(), "short".into());
        assert!(load(server_env(&env)).is_err(), "{key}");
    }
}

#[test]
fn compose_passes_each_feature_key_to_the_server_only_with_an_empty_default() {
    let migrate = service("migrate").join("\n");
    let server = environment_of("server");
    for key in all_keys() {
        let (_, v) = server
            .iter()
            .find(|(k, _)| k == key)
            .unwrap_or_else(|| panic!("{key} is not passed to server"));
        assert_eq!(
            v,
            &format!(
                "${{{key}:-${{{}:-}}}}",
                key.replacen("WRAPT", "WORKPLACE", 1)
            ),
            "{key}: the empty default chain"
        );
        assert!(!migrate.contains(key), "{key} must not reach migrate");
    }
    // An `.env` from before the keys existed still interpolates and the server still loads.
    let mut old = sample_env();
    for key in all_keys() {
        old.remove(key);
    }
    for (_, v) in server {
        interpolate(&v, &old).expect("a missing feature key must not stop compose");
    }
    let vars = server_env(&old);
    for key in all_keys() {
        assert_eq!(vars.get(key).map(String::as_str), Some(""), "{key}");
    }
    // The server still starts: every empty feature key reads as unset, as an absent one.
    let config = load(vars).unwrap_or_else(|e| panic!("an old .env must still start: {e:?}"));
    assert!(config.threads.seat_key_bytes().unwrap().is_none());
    assert!(config.integrations.master_key().is_none());
    assert!(config.integrations.check().is_empty());
    assert!(
        config
            .files
            .as_ref()
            .is_none_or(|f| f.media.grant_key.is_none())
    );
    assert!(config.identity.tickets.signing_key.is_none());
    // The move's seal key: the config loads without it, and the move itself refuses by name.
    let refusal = config.relocation.seal_key_required("selfhost").unwrap_err();
    assert!(
        refusal.to_string().contains("wrapt server upgrade"),
        "{refusal}"
    );
}

#[test]
fn the_example_lists_each_feature_key_empty_with_a_comment_above() {
    let text = example();
    let lines: Vec<&str> = text.lines().collect();
    for key in all_keys() {
        assert_eq!(
            parse_env(&text).get(key).map(String::as_str),
            Some(""),
            "{key}"
        );
        let at = lines
            .iter()
            .position(|l| l.starts_with(&format!("{key}=")))
            .unwrap();
        // The comment block right above the line.
        let above = lines[..at]
            .iter()
            .rev()
            .take_while(|l| l.starts_with('#'))
            .copied()
            .collect::<Vec<_>>();
        assert!(!above.is_empty(), "{key} has no comment above it");
        let above = above
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join(" ")
            .to_lowercase();
        if key == SIGNING_KEY {
            assert!(above.contains("quoted") && above.contains("pem"), "{above}");
        }
        // Where losing the key makes stored data unreadable, the comment says so.
        if KEYS[..3].contains(&key) {
            assert!(above.contains("unreadable"), "{key}: {above}");
        }
    }
}

#[test]
fn no_runner_thread_or_worktree_setting_is_present() {
    // The Threads seat key is a stored-credential key the server needs, not a runner setting.
    const SEAT: &str = "wrapt__threads__seat_key";
    // The Compose file also reads the key's Workplace spelling as a fallback (ADR-0124).
    const SEAT_LEGACY: &str = "workplace__threads__seat_key";
    // The one runner-facing line: Caddy's route for the runners that dial this server, and its
    // upstream variable (`wrapt server up --runner-links`). No runner runs in this stack.
    const LINK_VAR: &str = "wrapt_runner_link_upstream";
    const LINK_PATH: &str = "/api/internal/runner-link/v1";
    // OV4g-P: the key Caddy sends on the runner paths (Compose-interpolated, never in a service's
    // environment), the named matcher, and the two pairing paths beside the link path.
    const KEY_VAR: &str = "wrapt_runner_proxy_key";
    const MATCHER: &str = "@wrapt_runner";
    const CLAIM_PATH: &str = "/api/internal/runner-pairing/v1/claim";
    const STATUS_PATH: &str = "/api/internal/runner-pairing/v1/status";
    let text = compose();
    let lowered = text
        .to_lowercase()
        .replace(SEAT_LEGACY, "")
        .replace(SEAT, "")
        .replace(LINK_VAR, "")
        .replace(KEY_VAR, "")
        .replace(MATCHER, "")
        .replace(CLAIM_PATH, "")
        .replace(STATUS_PATH, "")
        .replace(LINK_PATH, "");
    for word in ["runner", "thread", "worktree"] {
        assert!(!lowered.contains(word), "{word} in compose.selfhost.yaml");
    }
    let documented = example();
    let example = documented
        .to_lowercase()
        .replace(SEAT, "")
        .replace(LINK_VAR, "")
        .replace(KEY_VAR, "");
    for line in example.lines().filter(|l| !l.trim_start().starts_with('#')) {
        for word in ["runner", "thread", "worktree"] {
            assert!(!line.contains(word), "{word} in {line}");
        }
    }
    // The key is documented, empty, with a comment above it, and the services' environments do
    // not carry it (the key reaches Caddy through the Compose-interpolated config only).
    let lines: Vec<&str> = documented.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == "WRAPT_RUNNER_PROXY_KEY=")
        .expect("the example documents WRAPT_RUNNER_PROXY_KEY, empty");
    assert!(lines[at - 1].starts_with('#'), "no comment above the key");
    for line in text.lines() {
        if line.contains("WRAPT_RUNNER_PROXY_KEY") {
            assert!(
                line.trim_start()
                    .starts_with("${WRAPT_RUNNER_LINK_UPSTREAM:+"),
                "the key is used outside the Caddyfile line: {line}"
            );
        }
    }
}

#[test]
fn published_ports_default_to_loopback() {
    let text = compose();
    let mut seen = 0;
    let mut in_ports = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed == "ports:" {
            in_ports = true;
            continue;
        }
        if in_ports {
            if let Some(entry) = trimmed.strip_prefix("- ") {
                let entry = entry.trim_matches('"');
                // The caddy profile is the one place meant to face the network.
                if entry.starts_with("80:") || entry.starts_with("443:") {
                    continue;
                }
                assert!(
                    entry.starts_with("${WRAPT_BIND:-${WORKPLACE_BIND:-127.0.0.1}}:")
                        || entry.starts_with("127.0.0.1:"),
                    "{entry}"
                );
                seen += 1;
            } else if !trimmed.starts_with('#') {
                in_ports = false;
            }
        }
    }
    assert!(seen >= 2, "server and blob ports are published: {seen}");
}

#[test]
fn secrets_have_no_default() {
    let text = compose();
    for line in text.lines() {
        for secret in [
            "WRAPT_PG_PASSWORD",
            "WRAPT__PRIVACY__PEPPER",
            "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
        ] {
            let mut rest = line;
            while let Some(i) = rest.find(&format!("${{{secret}")) {
                let after = &rest[i + 2 + secret.len()..];
                // Wrapt first, then the Workplace name; the chain ends in an empty value (a missing
                // secret surfaces as a Postgres or server start error, never as a Compose error).
                let older = secret.replacen("WRAPT", "WORKPLACE", 1);
                assert!(
                    after.starts_with(&format!(":-${{{older}:-}}}}")),
                    "{secret} needs the empty default chain in {line}"
                );
                rest = after;
            }
        }
    }
    // The Garage secrets are the one exception: only the empty default `:-}` is allowed (never
    // `:?`, never a value), because Compose interpolates every service, even one in a profile
    // that is off, and a required variable would break every start without Garage.
    for line in text.lines() {
        for secret in GARAGE_SECRETS {
            let mut rest = line;
            while let Some(i) = rest.find(&format!("${{{secret}")) {
                let after = &rest[i + 2 + secret.len()..];
                let older = secret.replacen("WRAPT", "WORKPLACE", 1);
                assert!(
                    after.starts_with(&format!(":-${{{older}:-}}}}")),
                    "{secret} needs the empty default in {line}"
                );
                rest = after;
            }
        }
    }
    // The two login passwords take only the empty default `:-}`, with no legacy chain: the names
    // are new, so no `WORKPLACE_` spelling exists.
    for line in text.lines() {
        for secret in DB_LOGIN_PASSWORDS {
            let mut rest = line;
            while let Some(i) = rest.find(&format!("${{{secret}")) {
                let after = &rest[i + 2 + secret.len()..];
                assert!(
                    after.starts_with(":-}"),
                    "{secret} needs the empty default only in {line}"
                );
                rest = after;
            }
        }
    }
    let example = parse_env(&example());
    for secret in [
        "WRAPT_PG_PASSWORD",
        "WRAPT_PG_APP_PASSWORD",
        "WRAPT_PG_MIGRATOR_PASSWORD",
        "WRAPT__PRIVACY__PEPPER",
        "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
    ] {
        assert_eq!(
            example.get(secret).map(String::as_str),
            Some(""),
            "{secret}"
        );
    }
}

#[test]
fn images_are_pinned_to_the_version_and_never_latest() {
    let text = compose();
    let mut images = 0;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(image) = trimmed.strip_prefix("image: ") {
            images += 1;
            assert!(!image.contains("latest"), "{image}");
            assert!(image.contains(':'), "image without a tag: {image}");
            if image.contains("WRAPT_IMAGE") {
                assert!(
                    image.contains("}}:${WRAPT_VERSION:-${WORKPLACE_VERSION:-}}"),
                    "{image}"
                );
            }
        }
    }
    assert!(images >= 4, "{images}");
    assert!(
        text.contains("type: image"),
        "the web app is an image volume"
    );
    assert!(
        text.contains("source: ${WRAPT_WEB_IMAGE:-${WORKPLACE_WEB_IMAGE:-ghcr.io/wrapt-sh/wrapt-web}}:${WRAPT_VERSION:-${WORKPLACE_VERSION:-}}"),
        "the web image is pinned to the version too"
    );
}

/// Docker mounts an image only when it creates a container. After a restart of the computer the mount
/// of a container that Docker starts again is an empty folder, so the server has a copy in a volume.
#[test]
fn the_server_survives_a_restart_of_the_computer_without_its_image_mount() {
    let text = compose();
    let service = |name: &str| {
        text.split(&format!("\n  {name}:\n"))
            .nth(1)
            .unwrap()
            .lines()
            .take_while(|l| l.is_empty() || l.starts_with("    ") || l.starts_with("  #"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let server = service("server");
    assert!(server.contains("- web-data:/app/dist:ro"), "{server}");
    assert!(!server.contains("type: image"), "{server}");
    let init = service("volumes-init");
    assert!(
        init.contains("type: image") && init.contains("- web-data:/dist"),
        "{init}"
    );
    // This service runs again with every `wrapt server up`, also when its own mount is empty.
    assert!(init.contains("[ ! -f /web/index.html ]"), "{init}");
}

/// Runs what `volumes-init` runs, on folders below `at` instead of the container's. `cp` fails for
/// the file named `broken`.
#[cfg(unix)]
fn copy_the_web_app(at: &Path, broken: &str) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let text = compose();
    let script: String = text
        .split("\n  volumes-init:\n")
        .nth(1)
        .and_then(|s| s.split("      - |\n").nth(1))
        .and_then(|s| s.split("    volumes:\n").next())
        .unwrap()
        .lines()
        .map(|l| format!("{}\n", l.trim_start()))
        .collect::<String>()
        .replace("$$", "$");
    let path = |name: &str| at.join(name).to_str().unwrap().to_owned();
    let script = script
        .replace("/var/lib/wrapt", &path("data"))
        .replace("/web", &path("web"))
        .replace("/dist", &path("dist"));
    let bin = at.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for (name, body) in [
        ("chown", "exit 0".to_owned()),
        (
            "cp",
            format!(
                "for f in \"$@\"; do case \"$f\" in */{broken}) \
                 echo 'no space left' >&2; bad=1 ;; esac; done\n\
                 [ -z \"$bad\" ] || exit 1\nexec /bin/cp \"$@\""
            ),
        ),
    ] {
        std::fs::write(bin.join(name), format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(bin.join(name), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::process::Command::new("/bin/sh")
        .args(["-c", &script])
        .env("PATH", format!("{}:/usr/bin:/bin", bin.display()))
        .status()
        .unwrap()
        .success()
}

/// A file that could not be copied stops the start. The entry page is what says that the copy is
/// whole, so it must not be there then, or no later start would repair the rest.
#[cfg(unix)]
#[test]
fn a_web_app_that_was_copied_in_part_stops_the_start_and_is_copied_again() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    std::fs::create_dir_all(at.join("web/assets")).unwrap();
    std::fs::create_dir_all(at.join("dist/old")).unwrap();
    for (name, body) in [
        ("web/index.html", "new"),
        ("web/assets/app.js", "app"),
        ("web/with space.svg", "icon"),
        ("web/sw.js", "worker"),
        ("dist/index.html", "old"),
        ("dist/old/app.js", "old"),
    ] {
        std::fs::write(at.join(name), body).unwrap();
    }
    assert!(!copy_the_web_app(at, "sw.js"), "the start goes on");
    assert!(!at.join("dist/index.html").exists());

    assert!(copy_the_web_app(at, "none"));
    let read = |name: &str| std::fs::read_to_string(at.join("dist").join(name)).unwrap();
    assert_eq!(read("index.html"), "new");
    assert_eq!(read("assets/app.js"), "app");
    assert_eq!(read("with space.svg"), "icon");
    assert_eq!(read("sw.js"), "worker");
    assert!(!at.join("dist/old").exists(), "the old version is gone");

    // After a restart of the computer the mount is empty: what was copied stays.
    std::fs::remove_dir_all(at.join("web")).unwrap();
    std::fs::create_dir(at.join("web")).unwrap();
    assert!(copy_the_web_app(at, "none"));
    assert_eq!(read("index.html"), "new");
}

#[test]
fn every_wrapt_variable_in_the_file_is_documented_in_the_example() {
    let text = compose();
    let documented: Vec<String> = example()
        .lines()
        .map(|l| l.trim_start_matches('#').trim().to_owned())
        .collect();
    let mut names = std::collections::BTreeSet::new();
    let mut rest = text.as_str();
    while let Some(i) = rest.find("${WRAPT") {
        let after = &rest[i + 2..];
        let end = after
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .unwrap();
        names.insert(after[..end].to_owned());
        rest = &after[end..];
    }
    assert!(names.contains("WRAPT_VERSION"));
    for name in names {
        assert!(
            documented
                .iter()
                .any(|l| l.starts_with(&format!("{name}="))),
            "{name} is not documented in .env.selfhost.example"
        );
    }
}

#[test]
fn the_server_waits_for_postgres_and_the_volume_init_and_reads_an_optional_extra_env() {
    let server = service("server").join("\n");
    assert!(server.contains("--with-worker"));
    assert!(server.contains("condition: service_healthy"));
    assert!(server.contains("condition: service_completed_successfully"));
    assert!(server.contains("path: extra.env"));
    assert!(server.contains("required: false"));
    assert!(server.contains("restart: unless-stopped"));
    for profile in ["migrate", "caddy", "clickhouse", "analytics"] {
        assert!(
            compose().contains(&format!("profiles: [\"{profile}\"]")),
            "{profile}"
        );
    }
    let clickhouse = service("clickhouse").join("\n");
    assert!(clickhouse.contains("WRAPT_CH_PASSWORD"));
    assert!(
        clickhouse.contains("exit 1"),
        "the entrypoint refuses an empty password"
    );
}

// -------------------------------------------------------------------------------------------
// The `garage` profile (OS3d-3, plan D1, D2, D5, D5b)
// -------------------------------------------------------------------------------------------

/// The four Garage secrets: generated by `wrapt server up --with-garage`, never defaulted.
const GARAGE_SECRETS: [&str; 4] = [
    "WRAPT_GARAGE_RPC_SECRET",
    "WRAPT_GARAGE_ADMIN_TOKEN",
    "WRAPT_GARAGE_ACCESS_KEY",
    "WRAPT_GARAGE_SECRET_KEY",
];

/// The six settings `wrapt server up --with-garage` writes into `garage.env`, as `wrapt` writes them
/// (`garage_env_text` in `crates/apps/cli/src/server.rs`; the crates cannot share the function,
/// so the lines are repeated here and the CLI tests assert the same six).
fn garage_env_sample() -> BTreeMap<String, String> {
    let secret = "ab".repeat(32);
    parse_env(&format!(
        "WRAPT__FILES__S3__ENDPOINT=http://garage:3900\n\
         WRAPT__FILES__S3__PUBLIC_ENDPOINT=http://localhost:3900\n\
         WRAPT__FILES__S3__REGION=garage\n\
         WRAPT__FILES__S3__FORCE_PATH_STYLE=true\n\
         WRAPT__FILES__S3__ACCESS_KEY_ID=GK0123456789abcdef01234567\n\
         WRAPT__FILES__S3__SECRET_ACCESS_KEY={secret}\n\
         WRAPT__FILES__CREATE_BUCKETS=true\n",
    ))
}

#[test]
fn the_garage_service_is_optional_pinned_like_the_development_stack_and_has_no_shell_init() {
    let garage = service("garage").join("\n");
    assert!(garage.contains("profiles: [\"garage\"]"), "{garage}");
    assert!(garage.contains("image: dxflrs/garage:v2.4.1"), "{garage}");
    let dev = std::fs::read_to_string(root().join("compose.yaml")).unwrap();
    assert!(
        dev.contains("image: dxflrs/garage:v2.4.1"),
        "the development stack pins the same tag"
    );
    assert!(
        garage.contains(r#"command: ["/garage", "server", "--single-node", "--default-bucket"]"#),
        "{garage}"
    );
    assert!(garage.contains(r#"test: ["CMD", "/garage", "status"]"#));
    assert!(garage.contains("garage-meta:/var/lib/garage/meta"));
    assert!(garage.contains("garage-data:/var/lib/garage/data"));
    let compose = compose();
    let volumes = compose.split("\nvolumes:\n").last().unwrap();
    for volume in ["garage-meta:", "garage-data:"] {
        assert!(
            volumes
                .lines()
                .any(|l| l.trim_end() == format!("  {volume}"))
        );
    }
}

#[test]
fn the_garage_secrets_are_interpolated_with_an_empty_default_only() {
    let env = environment_of("garage");
    let get = |k: &str| {
        env.iter()
            .find(|(name, _)| name == k)
            .unwrap_or_else(|| panic!("{k}"))
            .1
            .clone()
    };
    for (garage, wrapt) in [
        ("GARAGE_RPC_SECRET", "WRAPT_GARAGE_RPC_SECRET"),
        ("GARAGE_ADMIN_TOKEN", "WRAPT_GARAGE_ADMIN_TOKEN"),
        ("GARAGE_DEFAULT_ACCESS_KEY", "WRAPT_GARAGE_ACCESS_KEY"),
        ("GARAGE_DEFAULT_SECRET_KEY", "WRAPT_GARAGE_SECRET_KEY"),
    ] {
        let older = wrapt.replacen("WRAPT", "WORKPLACE", 1);
        assert_eq!(get(garage), format!("${{{wrapt}:-${{{older}:-}}}}"));
    }
    assert_eq!(
        get("GARAGE_DEFAULT_BUCKET"),
        "${WRAPT_GARAGE_BUCKET:-${WORKPLACE_GARAGE_BUCKET:-workplace-files}}"
    );
    // The server never gets them through the environment block; garage.env carries the pair.
    for (k, v) in environment_of("server") {
        assert!(
            !k.starts_with("GARAGE_") && !v.contains("WRAPT_GARAGE"),
            "{k}"
        );
    }
    // Interpolating with nothing set (as `config --profile '*'` does) never fails.
    let empty = BTreeMap::new();
    for (_, v) in env {
        interpolate(&v, &empty).unwrap();
    }
}

#[test]
fn garage_publishes_the_s3_port_on_the_bind_address_and_nothing_else() {
    let garage = service("garage");
    let entries: Vec<String> = garage
        .iter()
        .map(|l| l.trim())
        .filter(|l| l.starts_with("- \"") && l.contains(':'))
        .map(|l| l.trim_start_matches("- ").trim_matches('"').to_owned())
        .collect();
    assert_eq!(
        entries,
        [
            "${WRAPT_BIND:-${WORKPLACE_BIND:-127.0.0.1}}:${WRAPT_GARAGE_PORT:-${WORKPLACE_GARAGE_PORT:-3900}}:3900"
        ]
    );
    let text = garage.join("\n");
    for rpc_or_admin in ["3901", "3903"] {
        assert!(
            !text.contains(rpc_or_admin),
            "{rpc_or_admin} must not be published"
        );
    }
}

#[test]
fn the_server_waits_for_garage_only_when_it_is_there_and_reads_garage_env_after_extra_env() {
    let server = service("server").join("\n");
    assert!(
        server
            .contains("      garage:\n        condition: service_healthy\n        required: false"),
        "{server}"
    );
    let extra = server.find("path: extra.env").unwrap();
    let garage = server.find("path: garage.env").unwrap();
    assert!(extra < garage, "extra.env first, garage.env after it");
    // A generated server's own files (OV4g) come after extra.env, so extra.env cannot override
    // them by accident.
    for file in ["setup.env", "pairing.env"] {
        let at = server
            .find(&format!("path: {file}"))
            .unwrap_or_else(|| panic!("the server does not read {file}"));
        assert!(extra < at, "extra.env first, {file} after it");
    }
    assert_eq!(
        server.matches("required: false").count(),
        9,
        "the garage and clickhouse depends_on, caddy.env, extra.env, garage.env, clickhouse.env, \
         analytics.env, setup.env and pairing.env are all optional"
    );
}

#[test]
fn the_garage_config_mirrors_the_development_file_and_is_mounted_where_garage_reads_it() {
    let compose = compose();
    assert!(
        service("garage")
            .join("\n")
            .contains("source: garage-toml\n      target: /etc/garage.toml")
            || service("garage")
                .join("\n")
                .contains("- source: garage-toml"),
    );
    let after = compose
        .split("\n  garage-toml:\n    content: |\n")
        .nth(1)
        .unwrap();
    let inline: Vec<&str> = after
        .lines()
        .take_while(|l| l.is_empty() || l.starts_with("      "))
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    let dev = std::fs::read_to_string(root().join("dev/garage.toml")).unwrap();
    let dev: Vec<&str> = dev
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .collect();
    assert_eq!(inline, dev);
}

#[test]
fn the_caddy_files_site_proxies_to_the_upstream_variable() {
    let compose = compose();
    assert!(compose.contains("reverse_proxy {$$WRAPT_FILES_UPSTREAM}"));
    assert!(!compose.contains("reverse_proxy server:8090"));
    let caddy = environment_of("caddy");
    let upstream = caddy
        .iter()
        .find(|(k, _)| k == "WRAPT_FILES_UPSTREAM")
        .expect("caddy gets the upstream");
    assert_eq!(
        upstream.1,
        "${WRAPT_FILES_UPSTREAM:-${WORKPLACE_FILES_UPSTREAM:-server:8090}}"
    );
    assert_eq!(
        parse_env(&example())
            .get("WRAPT_FILES_UPSTREAM")
            .map(String::as_str),
        Some("server:8090")
    );
}

#[test]
fn the_example_documents_the_garage_settings_with_empty_secrets() {
    let example = parse_env(&example());
    for secret in GARAGE_SECRETS {
        assert_eq!(
            example.get(secret).map(String::as_str),
            Some(""),
            "{secret}"
        );
    }
    for (key, value) in [
        ("WRAPT_GARAGE_PORT", "3900"),
        ("WRAPT_GARAGE_URL", "http://localhost:3900"),
        ("WRAPT_GARAGE_BUCKET", "workplace-files"),
    ] {
        assert_eq!(example.get(key).map(String::as_str), Some(value), "{key}");
    }
    // `COMPOSE_PROFILES` is not in the example: `wrapt server up --with-garage` writes it.
    assert!(!example.contains_key("COMPOSE_PROFILES"));
}

#[test]
fn a_garage_env_with_the_s3_backend_loads_through_the_selfhost_loader() {
    let mut env = sample_env();
    env.insert("WRAPT_FILES_BACKEND".into(), "s3".into());
    let mut vars = server_env(&env);
    vars.extend(garage_env_sample());
    let config = load(vars).unwrap();
    assert!(config.is_selfhost());
    let json = serde_json::to_value(&config).unwrap();
    assert_eq!(json["files"]["backend"], "s3", "{json}");
    assert_eq!(json["files"]["create_buckets"], true, "{json}");
    assert_eq!(
        json["files"]["s3"]["endpoint"], "http://garage:3900",
        "{json}"
    );
    assert_eq!(
        json["files"]["s3"]["public_endpoint"], "http://localhost:3900",
        "{json}"
    );
    assert_eq!(json["files"]["s3"]["region"], "garage", "{json}");
    assert_eq!(json["files"]["s3"]["force_path_style"], true, "{json}");

    // Without garage.env the default stays local disk.
    let default = serde_json::to_value(load(server_env(&sample_env())).unwrap()).unwrap();
    assert_eq!(default["files"]["backend"], "local", "{default}");
    assert_eq!(default["files"]["create_buckets"], false, "{default}");
}

// -------------------------------------------------------------------------------------------
// `wrapt server up --with-clickhouse`
// -------------------------------------------------------------------------------------------

/// The three settings `wrapt server up --with-clickhouse` writes into `clickhouse.env`, as `wrapt`
/// writes them (`clickhouse_env_text` in `crates/apps/cli/src/server.rs`; the crates cannot share
/// the function, so the lines are repeated here and the CLI tests assert the same three).
fn clickhouse_env_sample() -> BTreeMap<String, String> {
    parse_env(
        "WRAPT__CLICKHOUSE__URL=http://clickhouse:8123\n\
         WRAPT__CLICKHOUSE__USER=workplace\n\
         WRAPT__CLICKHOUSE__PASSWORD=0123456789abcdef0123456789abcdef0123456789abcdef\n", // gitleaks:allow
    )
}

#[test]
fn the_server_waits_for_clickhouse_only_when_it_is_there_and_reads_clickhouse_env_last() {
    let server = service("server").join("\n");
    assert!(
        server.contains(
            "      clickhouse:\n        condition: service_healthy\n        required: false"
        ),
        "{server}"
    );
    let extra = server.find("path: extra.env").unwrap();
    let garage = server.find("path: garage.env").unwrap();
    let clickhouse = server.find("path: clickhouse.env").unwrap();
    assert!(
        extra < garage && garage < clickhouse,
        "extra.env, garage.env, clickhouse.env: later files win"
    );
    assert!(
        server.contains("path: clickhouse.env\n        required: false"),
        "{server}"
    );
}

#[test]
fn a_clickhouse_env_loads_through_the_selfhost_loader_and_without_it_clickhouse_is_off() {
    let mut vars = server_env(&sample_env());
    vars.extend(clickhouse_env_sample());
    let config = load(vars).unwrap();
    let ch = config
        .clickhouse
        .expect("configured")
        .into_configured()
        .unwrap();
    assert_eq!(ch.url, "http://clickhouse:8123");
    assert_eq!(ch.user, "workplace");
    assert_eq!(
        ch.password.expose(),
        "0123456789abcdef0123456789abcdef0123456789abcdef"
    );
    let none = load(server_env(&sample_env())).unwrap();
    assert!(
        none.clickhouse
            .and_then(wrapt_clickhouse::ClickHouseConfig::into_configured)
            .is_none()
    );
}

#[test]
fn the_clickhouse_service_creates_the_user_the_server_connects_as() {
    let service = service("clickhouse").join("\n");
    assert!(
        service.contains("CLICKHOUSE_USER: ${WRAPT_CH_USER:-${WORKPLACE_CH_USER:-workplace}}"),
        "{service}"
    );
    // The user clickhouse.env names is the one the service creates: the default is `workplace`.
    assert_eq!(
        clickhouse_env_sample()["WRAPT__CLICKHOUSE__USER"],
        "workplace"
    );
    assert_eq!(
        parse_env(&example())
            .get("WRAPT_CH_USER")
            .map(String::as_str),
        Some("workplace")
    );
}

#[test]
fn when_extra_env_and_clickhouse_env_set_the_same_name_clickhouse_env_wins() {
    // Compose loads `env_file` entries in order and a later file replaces an earlier one, so the
    // server sees the clickhouse.env value (server_env + extra.env, then garage.env, then
    // clickhouse.env).
    let mut vars = server_env(&sample_env());
    vars.insert(
        "WRAPT__CLICKHOUSE__URL".into(),
        "http://elsewhere.example:8123".into(),
    );
    vars.insert("WRAPT__CLICKHOUSE__USER".into(), "by-hand".into());
    vars.extend(clickhouse_env_sample());
    let config = load(vars).unwrap();
    let ch = config.clickhouse.unwrap();
    assert_eq!(ch.url, "http://clickhouse:8123");
    assert_eq!(ch.user, "workplace");
}

#[test]
fn the_example_documents_the_one_step_clickhouse_path_and_keeps_the_password_empty() {
    let text = example();
    let example = parse_env(&text);
    assert_eq!(
        example.get("WRAPT_CH_PASSWORD").map(String::as_str),
        Some("")
    );
    assert!(
        text.contains("--with-clickhouse"),
        "the one-step path is named"
    );
    assert!(!example.contains_key("COMPOSE_PROFILES"));
}

#[test]
fn migrate_gets_the_clickhouse_connection_and_waits_for_the_store_when_it_is_there() {
    let migrate = service("migrate").join("\n");
    assert!(
        migrate.contains(
            "      clickhouse:\n        condition: service_healthy\n        required: false"
        ),
        "{migrate}"
    );
    let extra = migrate.find("path: extra.env").unwrap();
    let clickhouse = migrate.find("path: clickhouse.env").unwrap();
    assert!(extra < clickhouse, "clickhouse.env after extra.env");
    assert!(
        migrate.contains("path: clickhouse.env\n        required: false"),
        "{migrate}"
    );
}

// -------------------------------------------------------------------------------------------
// `wrapt server up --with-analytics` (ADR-0133)
// -------------------------------------------------------------------------------------------

/// The revenue settings that `wrapt server up --with-analytics` writes into `analytics.env`
/// (`analytics_env_text` in `crates/apps/cli/src/server.rs`; the CLI tests assert the same lines).
fn analytics_env_sample() -> BTreeMap<String, String> {
    parse_env(
        &[
            "WRAPT__REVENUE__DBT__RUNNER=service",
            "WRAPT__REVENUE__DBT__URL=http://revenue-dbt:8700",
            "WRAPT__REVENUE__DBT__TOKEN=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", // gitleaks:allow
            "WRAPT__ANALYTICS__COLLECTOR__ENABLED=true",
            "WRAPT__ANALYTICS__COLLECTOR__POLICY_SIGNING_KEY=AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=", // gitleaks:allow
        ]
        .join("\n"),
    )
}

#[test]
fn a_stopped_server_gets_the_time_it_needs_to_finish() {
    let server = service("server").join("\n");
    let seconds: u64 = server
        .split_once("stop_grace_period: ")
        .and_then(|(_, rest)| rest.split_once("s\n"))
        .expect("Docker's own 10 s are too short")
        .0
        .parse()
        .unwrap();
    assert!(seconds > wrapt_app::worker::DEFAULT_DRAIN_TIMEOUT.as_secs());
}

#[cfg(feature = "bundled-plugins")]
#[test]
fn an_analytics_env_makes_the_server_ask_the_revenue_service_and_without_it_nothing_runs() {
    use wrapt_app::config::DbtRunnerKind;
    let mut vars = server_env(&sample_env());
    vars.extend(analytics_env_sample());
    let config = load(vars).unwrap();
    let collector = &config.analytics.collector;
    assert!(collector.enabled && collector.policy_signing_key.is_some());
    assert!(
        !format!("{collector:?}").contains("AAECAwQF"),
        "{collector:?}"
    );
    let dbt = config.revenue.dbt;
    assert_eq!(dbt.runner, DbtRunnerKind::Service);
    assert!(!format!("{dbt:?}").contains("0123456789abcdef"), "{dbt:?}");
    let runner = wrapt_app::ServiceRunner::from_config(&dbt).expect("complete");
    assert!(format!("{runner:?}").contains("http://revenue-dbt:8700"));
    let without = load(server_env(&sample_env())).unwrap();
    assert!(!without.analytics.collector.enabled);
    assert_eq!(without.revenue.dbt.runner, DbtRunnerKind::None);

    let server = service("server").join("\n");
    let clickhouse = server.find("path: clickhouse.env").unwrap();
    let analytics = server.find("path: analytics.env").unwrap();
    assert!(clickhouse < analytics);
    assert!(server.contains("path: analytics.env\n        required: false"));
}

/// The service can do one thing and has what that needs: two secrets of its own, no port on the
/// host, no volume, no Docker socket, nothing it could write to but a temporary directory.
#[test]
fn the_revenue_service_is_internal_and_has_only_what_it_needs() {
    let service = service("revenue-dbt").join("\n");
    for line in [
        "image: ${WRAPT_DBT_IMAGE:-ghcr.io/wrapt-sh/wrapt-dbt}:${WRAPT_VERSION:-${WORKPLACE_VERSION:-}}",
        "profiles: [\"analytics\"]",
        "restart: unless-stopped",
        "read_only: true",
        "cap_drop: [\"ALL\"]",
        "no-new-privileges:true",
        "WRAPT_DBT_SERVICE_TOKEN: ${WRAPT_DBT_TOKEN:-}",
        "DBT_CLICKHOUSE_HOST: clickhouse",
        "DBT_CLICKHOUSE_USER: ${WRAPT_CH_USER:-${WORKPLACE_CH_USER:-workplace}}",
        "DBT_CLICKHOUSE_PASSWORD: ${WRAPT_CH_PASSWORD:-${WORKPLACE_CH_PASSWORD:-}}",
        "/opt/wrapt-dbt/service/wrapt_dbt_service.py",
    ] {
        assert!(service.contains(line), "{line} is missing in\n{service}");
    }
    for never in [
        "ports:",
        "volumes:",
        "docker.sock",
        "env_file:",
        "WRAPT_PG_",
    ] {
        assert!(!service.contains(never), "{never} in\n{service}");
    }
    let example = parse_env(&example());
    assert_eq!(example.get("WRAPT_DBT_TOKEN").map(String::as_str), Some(""));
}

/// The key that signs the consent policy is in `.env` (empty in the example) and reaches the
/// server in `analytics.env` only: a line for the collector in the `environment:` block would win
/// over that file and turn it off, or on, for everybody.
#[test]
fn the_collector_is_configured_by_analytics_env_only() {
    let documented = example();
    let lines: Vec<&str> = documented.lines().collect();
    let at = lines
        .iter()
        .position(|l| *l == "WRAPT_COLLECT_POLICY_KEY=")
        .expect("the example documents WRAPT_COLLECT_POLICY_KEY, empty");
    assert!(lines[at - 1].starts_with('#'), "no comment above the key");
    assert!(
        compose()
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .all(|l| !l.contains("COLLECT")),
        "the collector's settings do not belong in the Compose file"
    );
}

/// On `/_hx/*`, and only there, Caddy keeps the headers with which a site's host names the site
/// and its visitor. `dev/selfhost-caddy-check.sh` proves what the server gets, with a real Caddy.
#[test]
fn caddy_trusts_the_headers_of_a_sender_on_the_paths_of_visits_only() {
    let compose = compose();
    let lines: Vec<&str> = compose.lines().map(str::trim).collect();
    let at = lines
        .iter()
        .position(|l| *l == "reverse_proxy /_hx/* server:8080 {")
        .expect("the rule for visits");
    assert_eq!(lines[at + 1], "trusted_proxies 0.0.0.0/0 ::/0");
    assert_eq!(lines[at + 2], "}");
    assert_eq!(
        lines[at + 3],
        "reverse_proxy server:8080",
        "every other path keeps the plain rule"
    );
    // The scheme is not one of the three headers: Caddy says what it saw.
    assert_eq!(lines[at - 1], "request_header /_hx/* -X-Forwarded-Proto");
    // A site passes these answers on as its own; HTTP/3 is this server's, not the site's.
    assert_eq!(lines[at - 2], "header /_hx/* -Alt-Svc");
    assert_eq!(compose.matches("trusted_proxies").count(), 1);
}

#[test]
fn the_server_reads_caddy_env_before_extra_env_so_the_operator_wins() {
    let server = service("server").join("\n");
    let caddy = server.find("path: caddy.env").expect("caddy.env is loaded");
    let extra = server.find("path: extra.env").unwrap();
    assert!(caddy < extra, "caddy.env first, extra.env after it");
    assert!(
        server.contains("path: caddy.env\n        required: false"),
        "{server}"
    );
}

#[test]
fn the_server_connects_as_the_app_login_and_migrates_as_the_migrator() {
    let vars = server_env(&sample_env());
    assert_eq!(
        vars["WRAPT__DB__URL"],
        "postgres://harness_app:fedcba9876543210@postgres:5432/workplace"
    );
    assert_eq!(
        vars["WRAPT__MIGRATOR__URL"],
        "postgres://harness_migrator:0f1e2d3c4b5a6978@postgres:5432/workplace"
    );
}

#[test]
fn the_migrate_service_connects_as_app_and_migrates_as_the_migrator() {
    let env = sample_env();
    let vars: HashMap<String, String> = environment_of("migrate")
        .into_iter()
        .map(|(k, v)| (k, interpolate(&v, &env).unwrap()))
        .collect();
    assert_eq!(
        vars["WRAPT__DB__URL"],
        "postgres://harness_app:fedcba9876543210@postgres:5432/workplace"
    );
    assert_eq!(
        vars["WRAPT__MIGRATOR__URL"],
        "postgres://harness_migrator:0f1e2d3c4b5a6978@postgres:5432/workplace"
    );
}

#[test]
fn the_postgres_service_gets_both_passwords_and_the_script_twice_and_checks_over_tcp() {
    let block = service("postgres").join("\n");
    let env: HashMap<String, String> = environment_of("postgres").into_iter().collect();
    for key in DB_LOGIN_PASSWORDS {
        assert_eq!(env[key], format!("${{{key}:-}}"));
    }
    assert!(block.contains(
        "- source: pg-roles\n        target: /usr/local/bin/wrapt-pg-roles\n        mode: 0555"
    ));
    assert!(block.contains(
        "- source: pg-roles-init\n        target: /docker-entrypoint-initdb.d/10-wrapt-roles.sh\n        mode: 0555"
    ));
    assert!(block.contains("pg_isready -h 127.0.0.1 -U $${POSTGRES_USER} -d $${POSTGRES_DB}"));
    assert!(
        compose()
            .lines()
            .take(3)
            .any(|l| l == "# wrapt-db-roles: 1"),
        "the marker comment is near the top"
    );
}

#[test]
fn the_roles_script_makes_two_logins_with_the_documented_attributes() {
    let script = config_content("pg-roles");
    assert!(script.starts_with("#!/bin/sh\n"));
    assert!(script.contains("\nset -eu\n"));
    let (provision, verify) = script.split_once("# verify:").expect("a verify part");
    // Provision: one psql over the socket, never TCP.
    assert_eq!(provision.matches("psql ").count(), 1);
    assert!(!provision.contains(" -h "));
    assert!(provision.contains("ON_ERROR_STOP=1"));
    assert!(
        provision.contains("CREATE ROLE harness_migrator LOGIN CREATEROLE PASSWORD :'mig_pw';")
    );
    assert!(provision.contains("ALTER ROLE harness_migrator LOGIN CREATEROLE PASSWORD :'mig_pw';"));
    assert!(provision.contains(
        "CREATE ROLE harness_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD :'app_pw';"
    ));
    assert!(provision.contains(
        "ALTER ROLE harness_app LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE PASSWORD :'app_pw';"
    ));
    assert!(provision.contains("GRANT CREATE ON DATABASE :\"db\" TO harness_migrator;"));
    assert!(provision.contains("GRANT CREATE ON SCHEMA public TO harness_migrator;"));
    assert!(provision.contains("usage: wrapt-pg-roles provision|verify"));
    assert!(provision.contains("exit 2"));
    // Verify: TCP to the service name, never loopback, with a wrong-password check and the
    // attribute and privilege checks.
    assert!(verify.contains("-h postgres"));
    assert!(!script.contains("localhost"));
    assert!(!script.contains("127.0.0.1"));
    assert!(verify.contains("not-the-password"));
    assert!(verify.contains("rolsuper"));
    assert!(verify.contains("rolcreaterole"));
    assert!(
        verify.contains("has_database_privilege('harness_migrator', current_database(), 'CREATE')")
    );
    assert!(verify.contains("has_schema_privilege('harness_migrator', 'public', 'CREATE')"));
    assert!(verify.contains("PGPASSWORD="));
    // No password literal: the passwords come from the environment only.
    for line in script.lines() {
        assert!(
            !line.contains("PASSWORD '") || line.contains("PASSWORD :'"),
            "a password literal in {line}"
        );
    }
}

#[test]
fn the_init_wrapper_runs_provision_only() {
    assert_eq!(
        config_content("pg-roles-init"),
        "#!/bin/sh\nexec /usr/local/bin/wrapt-pg-roles provision\n"
    );
}

/// ADR-0003: a password never appears in a command line. `provision` runs against a fake `psql`
/// that records its arguments and its input.
#[cfg(unix)]
#[test]
fn provision_passes_the_passwords_through_the_environment_not_the_command_line() {
    use std::os::unix::fs::PermissionsExt as _;
    use std::process::Command;

    let dir = std::env::temp_dir().join(format!("wrapt-pg-roles-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("wrapt-pg-roles");
    std::fs::write(&script, config_content("pg-roles")).unwrap();
    let fake = dir.join("psql");
    std::fs::write(
        &fake,
        "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\"; done > \"$FAKE_DIR/argv\"\ncat > \"$FAKE_DIR/stdin\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();

    let (app_pw, mig_pw) = ("app-secret-fictional-1", "mig-secret-fictional-2"); // gitleaks:allow (fictional test passwords)
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let status = Command::new("sh")
        .arg(&script)
        .arg("provision")
        .env("PATH", path)
        .env("FAKE_DIR", &dir)
        .env("POSTGRES_USER", "workplace")
        .env("POSTGRES_DB", "workplace")
        .env("WRAPT_PG_APP_PASSWORD", app_pw)
        .env("WRAPT_PG_MIGRATOR_PASSWORD", mig_pw)
        .status()
        .unwrap();
    assert!(status.success());

    let argv = std::fs::read_to_string(dir.join("argv")).unwrap();
    let stdin = std::fs::read_to_string(dir.join("stdin")).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
    for secret in [app_pw, mig_pw] {
        assert!(
            !argv.contains(secret),
            "a password in the arguments: {argv}"
        );
        assert!(!stdin.contains(secret), "a password in the input");
    }
    assert!(
        !argv.contains("app_pw=") && !argv.contains("mig_pw="),
        "{argv}"
    );
    assert!(stdin.contains("\\getenv app_pw WRAPT_PG_APP_PASSWORD"));
    assert!(stdin.contains("\\getenv mig_pw WRAPT_PG_MIGRATOR_PASSWORD"));
}

// --- OV1b: the published bind drives the proven-local rule -------------------------------------

const PUBLISHED_BIND: &str = "WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND";

#[test]
fn the_server_gets_the_published_bind_from_the_same_variable_that_publishes_the_ports() {
    // The default is the loopback bind the ports publish on.
    let vars = server_env(&sample_env());
    assert_eq!(
        vars.get(PUBLISHED_BIND).map(String::as_str),
        Some("127.0.0.1")
    );
    let config = load(vars).unwrap();
    assert!(config.identity.local_access.enabled);
    assert_eq!(
        config.identity.local_access.published_bind.as_deref(),
        Some("127.0.0.1")
    );

    // One value drives both: a changed WRAPT_BIND reaches the server, and an older WORKPLACE_BIND
    // does too.
    for (name, value) in [("WRAPT_BIND", "0.0.0.0"), ("WORKPLACE_BIND", "192.0.2.10")] {
        let mut env = sample_env();
        // The example sets WRAPT_BIND; the older name only counts when the newer one is absent.
        env.remove("WRAPT_BIND");
        env.insert(name.into(), value.into());
        let vars = server_env(&env);
        assert_eq!(vars.get(PUBLISHED_BIND).map(String::as_str), Some(value));
        let config = load(vars).unwrap();
        assert_eq!(
            config.identity.local_access.published_bind.as_deref(),
            Some(value)
        );
    }

    // The ports use the same expression as the setting.
    let (_, raw) = environment_of("server")
        .into_iter()
        .find(|(k, _)| k == PUBLISHED_BIND)
        .expect("the server passes the published bind");
    assert_eq!(raw, "${WRAPT_BIND:-${WORKPLACE_BIND:-127.0.0.1}}");
}
