//! Configuration and the origin guard (plan D6).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use garde::Validate;
use rstest::rstest;
use url::Url;
use wrapt_config::Secret;
use wrapt_core::ErrorCode;
use wrapt_core::HasErrorCode;
use wrapt_core::principal::Role;
use wrapt_identity::guard::{self, running_in_container_at};
use wrapt_identity::{IdentityConfig, IdentityError, RuntimeEnv};

fn config(origin: &str) -> IdentityConfig {
    IdentityConfig::new(Url::parse(origin).unwrap())
}

fn env(name: &str, addrs: &[&str], in_container: bool) -> RuntimeEnv {
    RuntimeEnv {
        env_name: name.to_owned(),
        listen_addrs: addrs
            .iter()
            .map(|a| a.parse::<SocketAddr>().unwrap())
            .collect(),
        in_container,
    }
}

const LOCAL: &str = "http://localhost:5173";

#[rstest]
#[case("http://localhost:5173")]
#[case("http://localhost")]
#[case("http://127.0.0.1:5173")]
#[case("http://[::1]:5173")]
fn an_http_origin_is_allowed_for_loopback_hosts_in_development(#[case] origin: &str) {
    let c = config(origin);
    guard::check(&c, &env("development", &[], false)).unwrap();
}

#[rstest]
#[case("production")]
#[case("staging")]
#[case("test")]
fn an_http_origin_is_refused_outside_development(#[case] name: &str) {
    let c = config(LOCAL);
    assert!(matches!(
        guard::check(&c, &env(name, &[], false)),
        Err(IdentityError::InsecureOrigin)
    ));
}

#[rstest]
#[case("http://wrapt.example")]
#[case("http://192.168.1.20:5173")]
#[case("http://localhost.example")]
#[case("http://10.0.0.1")]
#[case("http://0.0.0.0:5173")]
fn an_http_origin_with_another_host_is_refused_even_in_development(#[case] origin: &str) {
    let c = config(origin);
    assert!(matches!(
        guard::check(&c, &env("development", &[], false)),
        Err(IdentityError::InsecureOrigin)
    ));
}

#[rstest]
#[case("production")]
#[case("development")]
#[case("staging")]
fn an_https_origin_is_accepted_anywhere(#[case] name: &str) {
    let c = config("https://wrapt.example");
    guard::check(&c, &env(name, &["0.0.0.0:443"], false)).unwrap();
}

#[test]
fn an_unknown_scheme_is_refused() {
    let c = config("ftp://wrapt.example");
    assert!(matches!(
        guard::check(&c, &env("development", &[], false)),
        Err(IdentityError::InsecureOrigin)
    ));
}

#[test]
fn google_is_enabled_only_when_both_values_are_set() {
    let mut c = config(LOCAL);
    assert!(!c.google.enabled());
    c.google.client_id = "client-id.example".to_owned();
    assert!(!c.google.enabled());
    c.google.client_secret = Secret::new("");
    assert!(!c.google.enabled());
    c.google.client_secret = Secret::new("s3cret-value");
    assert!(c.google.enabled());
    c.google.client_id = String::new();
    assert!(!c.google.enabled());
    c.google.client_id = "   ".to_owned();
    assert!(!c.google.enabled());
}

#[test]
fn defaults_follow_the_plan() {
    let c = IdentityConfig::new(Url::parse(LOCAL).unwrap());
    assert_eq!(c.default_role, Role::Member);
    assert!(c.workspace_domains.is_empty());
    assert!(c.bootstrap_admins.is_empty());
    assert!(c.deprecated_dev_sign_in.is_none());
    assert_eq!(c.google.issuer_url.as_str(), "https://accounts.google.com/");
    assert!(!c.google.enabled());
    c.validate().unwrap();
}

#[test]
fn the_toml_section_deserializes() {
    let c: IdentityConfig = toml::from_str(
        r#"
        public_origin = "http://localhost:5173"
        workspace_domains = ["wrapt.example"]
        default_role = "member"
        bootstrap_admins = ["maya@wrapt.example"]
        [google]
        client_id = "id.example"
        client_secret = "s3cret-value"
        "#,
    )
    .unwrap();
    assert!(c.google.enabled());
    assert_eq!(c.bootstrap_admins, ["maya@wrapt.example"]);
    c.validate().unwrap();

    // Only the origin is required.
    let c: IdentityConfig = toml::from_str("public_origin = \"https://wrapt.example\"").unwrap();
    assert!(!c.google.enabled());
}

#[test]
fn unknown_keys_are_rejected() {
    assert!(
        toml::from_str::<IdentityConfig>("public_origin = \"https://wrapt.example\"\nsurprise = 1")
            .is_err()
    );
    assert!(
        toml::from_str::<IdentityConfig>(
            "public_origin = \"https://wrapt.example\"\n[google]\nclient_idd = \"x\""
        )
        .is_err()
    );
}

#[test]
fn validation_rejects_bad_values_without_echoing_them() {
    let mut c = config("https://wrapt.example/some/path?q=1");
    assert!(c.validate().is_err());
    c.public_origin = Url::parse("https://wrapt.example").unwrap();
    c.validate().unwrap();
    c.workspace_domains = vec!["Not A Domain".to_owned()];
    assert!(c.validate().is_err());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    c.bootstrap_admins = vec!["not-an-email".to_owned()];
    assert!(c.validate().is_err());
    c.bootstrap_admins = vec![];
    c.default_role = Role::Admin;
    assert!(c.validate().is_err());
    c.default_role = Role::Guest;
    c.validate().unwrap();
}

#[test]
fn no_secret_in_debug_or_errors() {
    let secret = "very-secret-client-secret-123";
    let mut c = config("http://wrapt.example");
    c.google.client_id = "client-id-visible.example".to_owned();
    c.google.client_secret = Secret::new(secret);
    c.bootstrap_admins = vec!["maya@wrapt.example".to_owned()];
    let debug = format!("{c:?} {:#?}", c.google);
    assert!(!debug.contains(secret), "{debug}");
    assert!(debug.contains("[redacted]"));
    let json = serde_json::to_string(&c).unwrap();
    assert!(!json.contains(secret), "{json}");

    for e in [
        guard::check(&c, &env("production", &["0.0.0.0:80"], false)).unwrap_err(),
        guard::check(
            &config("http://wrapt.example"),
            &env("development", &[], false),
        )
        .unwrap_err(),
    ] {
        for text in [e.to_string(), format!("{e:?}")] {
            assert!(!text.contains(secret), "{text}");
            assert!(!text.contains("wrapt.example"), "{text}");
            assert!(!text.contains("10.1.2.3"), "{text}");
            assert!(!text.contains("client-id-visible"), "{text}");
        }
        assert_eq!(e.error_code(), ErrorCode::Internal);
    }
}

#[test]
fn running_in_container_reads_the_marker_files_from_the_root() {
    let root = tempfile::tempdir().unwrap();
    assert!(!running_in_container_at(root.path()));
    std::fs::write(root.path().join(".dockerenv"), "").unwrap();
    assert!(running_in_container_at(root.path()));

    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("run")).unwrap();
    assert!(!running_in_container_at(root.path()));
    std::fs::write(root.path().join("run/.containerenv"), "").unwrap();
    assert!(running_in_container_at(root.path()));

    // A missing root is simply "not in a container".
    assert!(!running_in_container_at(&root.path().join("missing")));
    // The real root answers without panicking.
    let _ = guard::running_in_container();
}

#[rstest]
#[case("http://localhost:8080", "127.0.0.1:8080", false)]
#[case("http://127.0.0.1:8080", "127.0.0.1:8080", false)]
#[case("http://[::1]:8080", "[::1]:8080", false)]
#[case("http://localhost:8080", "0.0.0.0:8080", true)]
#[case("http://localhost:8080", "[::]:8080", true)]
#[case("https://wrapt.example", "0.0.0.0:8080", false)]
fn selfhost_accepts_a_loopback_http_origin_only_where_it_is_reachable_from_here(
    #[case] origin: &str,
    #[case] addr: &str,
    #[case] in_container: bool,
) {
    let c = config(origin);
    guard::check(&c, &env(guard::SELFHOST, &[addr], in_container)).unwrap();
}

#[rstest]
#[case("http://localhost:8080", "0.0.0.0:8080", false)]
#[case("http://localhost:8080", "192.168.1.20:8080", true)]
#[case("http://localhost:8080", "127.0.0.1:8080,0.0.0.0:80", false)]
#[case("http://localhost:8080", "", true)]
#[case("http://example.invalid", "127.0.0.1:8080", false)]
#[case("http://192.168.1.20:8080", "127.0.0.1:8080", false)]
#[case("ftp://localhost", "127.0.0.1:8080", false)]
fn selfhost_refuses_other_http_origins(
    #[case] origin: &str,
    #[case] addrs: &str,
    #[case] in_container: bool,
) {
    let c = config(origin);
    let list: Vec<&str> = addrs.split(',').filter(|a| !a.is_empty()).collect();
    assert!(matches!(
        guard::check(&c, &env(guard::SELFHOST, &list, in_container)),
        Err(IdentityError::InsecureOrigin)
    ));
}

#[test]
fn production_and_staging_still_refuse_a_loopback_http_origin() {
    let c = config("http://localhost:8080");
    for name in ["production", "staging"] {
        assert!(matches!(
            guard::check(&c, &env(name, &["127.0.0.1:8080"], false)),
            Err(IdentityError::InsecureOrigin)
        ));
    }
}
