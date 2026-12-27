//! `IntegrationsConfig` (D5, D7, D19): parsing, checks and redaction.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use garde::Validate;
use serde_json::json;
use wrapt_integrations::{IntegrationsConfig, KeyProviderKind};

const KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

#[test]
fn an_absent_section_is_valid_and_unconfigured() {
    let config: IntegrationsConfig = serde_json::from_value(json!({})).unwrap();
    assert_eq!(config.key_provider, KeyProviderKind::Local);
    assert!(config.master_key().is_none());
    assert!(config.validate().is_ok());
    assert!(config.check().is_empty());
}

#[test]
fn the_full_example_parses() {
    let config: IntegrationsConfig = serde_json::from_value(json!({
        "key_provider": "local",
        "local_master_key": KEY,
        "github": {"app_id": "123456", "private_key_path": "/run/github-app.pem",
                   "installation_id": "7001", "webhook_secret": "whsec"},
        "acme": {"base_url": "https://acme.example/api", "product_id": "p1", "token": "tok"}
    }))
    .unwrap();
    assert!(config.validate().is_ok());
    assert!(config.check().is_empty());
    assert_eq!(config.master_key().unwrap()[1], 1);
    let github = config.github.as_ref().unwrap();
    assert_eq!(github.api_base_url, "https://api.github.com");
    assert_eq!(github.installation_id.as_deref(), Some("7001"));
}

#[test]
fn kms_provider_is_refused_by_config() {
    let config: IntegrationsConfig =
        serde_json::from_value(json!({"key_provider": "kms"})).unwrap();
    let problems = config.check();
    assert_eq!(problems.len(), 1);
    assert!(problems[0].contains("KMS key provider is not built yet"));
}

#[test]
fn an_empty_master_key_counts_as_unset() {
    // Compose passes `${KEY:-}`, so an instance without the key sees an empty value: it means
    // "not set", the same as an absent key, and is not a configuration problem.
    let config: IntegrationsConfig =
        serde_json::from_value(json!({"local_master_key": ""})).unwrap();
    assert!(config.master_key().is_none());
    assert!(
        !config
            .check()
            .iter()
            .any(|p| p.contains("local_master_key")),
        "{:?}",
        config.check()
    );
}

#[test]
fn a_master_key_of_the_wrong_length_is_refused() {
    for bad in ["not base64!", "AAEC", &"A".repeat(60)] {
        let config: IntegrationsConfig =
            serde_json::from_value(json!({"local_master_key": bad})).unwrap();
        assert!(config.master_key().is_none(), "{bad}");
        assert!(
            config
                .check()
                .iter()
                .any(|p| p.contains("local_master_key")),
            "{bad}"
        );
    }
}

#[test]
fn unknown_fields_are_refused() {
    assert!(serde_json::from_value::<IntegrationsConfig>(json!({"surprise": 1})).is_err());
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"github": {"app_id": "1",
            "private_key_path": "k", "surprise": 1}}))
        .is_err()
    );
}

#[test]
fn debug_and_serialize_redact_every_secret() {
    let config: IntegrationsConfig = serde_json::from_value(json!({
        "local_master_key": KEY,
        "github": {"app_id": "1", "private_key_path": "k", "webhook_secret": "whsec-very-secret"},
        "acme": {"base_url": "https://acme.example", "product_id": "p", "token": "tok-very-secret"}
    }))
    .unwrap();
    for text in [
        format!("{config:?}"),
        serde_json::to_string(&config).unwrap(),
    ] {
        assert!(!text.contains(KEY), "{text}");
        assert!(!text.contains("very-secret"), "{text}");
        assert!(text.contains("[redacted]"));
    }
}

#[test]
fn empty_required_strings_fail_validation() {
    let config: IntegrationsConfig = serde_json::from_value(json!({
        "github": {"app_id": "", "private_key_path": "k"}
    }))
    .unwrap();
    assert!(config.validate().is_err());
}

#[test]
fn google_config_requires_client_id_and_secret_together() {
    let only_id: IntegrationsConfig =
        serde_json::from_value(json!({"google": {"client_id": "cid.example"}})).unwrap();
    assert_eq!(
        only_id.check(),
        ["integrations.google: client_id and client_secret must be set together"]
    );
    let only_secret: IntegrationsConfig =
        serde_json::from_value(json!({"google": {"client_secret": "shh"}})).unwrap();
    assert_eq!(only_secret.check().len(), 1);
    let both: IntegrationsConfig = serde_json::from_value(
        json!({"google": {"client_id": "cid.example", "client_secret": "shh"}}),
    )
    .unwrap();
    assert!(both.validate().is_ok());
    assert!(both.check().is_empty());
    let google = both.google.as_ref().unwrap();
    assert_eq!(google.backfill_days, 90);
    assert_eq!(google.api_base_url, "https://www.googleapis.com");
    assert_eq!(google.meet_base_url, "https://meet.googleapis.com");
    assert_eq!(google.drive_base_url, "https://www.googleapis.com");
    assert_eq!(
        google.auth_url,
        "https://accounts.google.com/o/oauth2/v2/auth"
    );
    assert_eq!(google.token_url, "https://oauth2.googleapis.com/token");
    assert_eq!(google.revoke_url, "https://oauth2.googleapis.com/revoke");
    assert_eq!(
        google.userinfo_url,
        "https://openidconnect.googleapis.com/v1/userinfo"
    );
    // Neither is fine (the provider is simply not configured); the secret is redacted.
    let neither: IntegrationsConfig = serde_json::from_value(json!({"google": {}})).unwrap();
    assert!(neither.check().is_empty());
    let shown = format!("{both:?}{}", serde_json::to_string(&both).unwrap());
    assert!(!shown.contains("shh"));
}

#[test]
fn google_config_rejects_remote_http_urls() {
    for field in [
        "api_base_url",
        "meet_base_url",
        "drive_base_url",
        "auth_url",
        "token_url",
        "revoke_url",
        "userinfo_url",
    ] {
        let bad: IntegrationsConfig =
            serde_json::from_value(json!({"google": {field: "http://google.example/x"}})).unwrap();
        let problems = bad.check();
        assert_eq!(problems.len(), 1, "{field}: {problems:?}");
        assert!(
            problems[0].starts_with(&format!("integrations.google.{field}")),
            "{problems:?}"
        );
        let junk: IntegrationsConfig =
            serde_json::from_value(json!({"google": {field: "not a url"}})).unwrap();
        assert_eq!(junk.check().len(), 1, "{field}");
        for ok in [
            "https://stub.example/x",
            "http://localhost:9000/x",
            "http://127.0.0.1:9000",
            "http://[::1]:9000",
        ] {
            let good: IntegrationsConfig =
                serde_json::from_value(json!({"google": {field: ok}})).unwrap();
            assert!(good.check().is_empty(), "{field} {ok}");
        }
    }
}

#[test]
fn google_push_base_url_must_be_https() {
    for bad in [
        "http://wrapt.example",
        "http://localhost:5173",
        "ftp://x.example",
        "nope",
    ] {
        let config: IntegrationsConfig =
            serde_json::from_value(json!({"google": {"push_base_url": bad}})).unwrap();
        let problems = config.check();
        assert_eq!(problems.len(), 1, "{bad}");
        assert!(
            problems[0].starts_with("integrations.google.push_base_url"),
            "{problems:?}"
        );
    }
    let good: IntegrationsConfig =
        serde_json::from_value(json!({"google": {"push_base_url": "https://wrapt.example"}}))
            .unwrap();
    assert!(good.check().is_empty());
    // backfill_days is 1 to 365.
    for days in [0, 366] {
        let config: IntegrationsConfig =
            serde_json::from_value(json!({"google": {"backfill_days": days}})).unwrap();
        assert!(config.validate().is_err(), "{days}");
    }
    let ok: IntegrationsConfig =
        serde_json::from_value(json!({"google": {"backfill_days": 365}})).unwrap();
    assert!(ok.validate().is_ok());
}

#[test]
fn granola_config_requires_folder_id_with_api_key() {
    let config: IntegrationsConfig =
        serde_json::from_value(json!({"granola": {"api_key": "gk-1"}})).unwrap();
    let problems = config.check();
    assert!(
        problems
            .iter()
            .any(|p| p.contains("integrations.granola.folder_id")),
        "{problems:?}"
    );
    let ok: IntegrationsConfig = serde_json::from_value(
        json!({"granola": {"api_key": "gk-1", "folder_id": "fol_AAAAAAAAAAAAAA"}}),
    )
    .unwrap();
    assert!(ok.validate().is_ok());
    assert!(ok.check().is_empty());
    assert_eq!(
        ok.granola.as_ref().unwrap().base_url,
        "https://public-api.granola.ai"
    );
    // no key: nothing is declared, a folder alone is fine
    let none: IntegrationsConfig =
        serde_json::from_value(json!({"granola": {"folder_id": "fol_AAAAAAAAAAAAAA"}})).unwrap();
    assert!(none.check().is_empty());
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"granola": {"surprise": 1}})).is_err()
    );
}

#[test]
fn granola_config_rejects_remote_http_base_url() {
    let with = |url: &str| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"granola": {
            "api_key": "gk-1", "folder_id": "fol_AAAAAAAAAAAAAA", "base_url": url}}))
        .unwrap()
        .check()
    };
    for good in [
        "https://public-api.granola.ai",
        "https://granola.example/api",
        "http://127.0.0.1:4010",
        "http://localhost:4010",
        "http://[::1]:4010",
    ] {
        assert!(with(good).is_empty(), "{good}");
    }
    for bad in [
        "http://public-api.granola.ai",
        "http://10.0.0.5:4010",
        "ftp://127.0.0.1",
        "not a url",
    ] {
        assert!(
            with(bad)
                .iter()
                .any(|p| p.contains("integrations.granola.base_url")),
            "{bad}"
        );
    }
}

#[test]
fn zoom_config_requires_the_three_credentials_together() {
    let check = |zoom: serde_json::Value| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"zoom": zoom}))
            .unwrap()
            .check()
    };
    for partial in [
        json!({"account_id": "a"}),
        json!({"account_id": "a", "client_id": "c"}),
        json!({"client_secret": "s"}),
    ] {
        assert!(
            check(partial.clone())
                .iter()
                .any(|p| p.contains("integrations.zoom")),
            "{partial}"
        );
    }
    assert!(check(json!({})).is_empty(), "nothing set declares nothing");
    let ok: IntegrationsConfig = serde_json::from_value(json!({"zoom": {
        "account_id": "a", "client_id": "c", "client_secret": "s"}}))
    .unwrap();
    assert!(ok.validate().is_ok());
    assert!(ok.check().is_empty());
    let zoom = ok.zoom.as_ref().unwrap();
    assert_eq!(zoom.base_url, "https://api.zoom.us");
    assert_eq!(zoom.oauth_url, "https://zoom.us");
    assert_eq!(zoom.backfill_days, 30);
    assert!(zoom.is_complete());
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"zoom": {"surprise": 1}})).is_err()
    );
    let bad_days: IntegrationsConfig =
        serde_json::from_value(json!({"zoom": {"backfill_days": 0}})).unwrap();
    assert!(bad_days.validate().is_err());
}

#[test]
fn zoom_config_rejects_remote_http_urls() {
    let with = |field: &str, url: &str| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"zoom": {
            "account_id": "a", "client_id": "c", "client_secret": "s", field: url}}))
        .unwrap()
        .check()
    };
    for field in ["base_url", "oauth_url"] {
        for good in [
            "https://api.zoom.us",
            "http://127.0.0.1:4010",
            "http://localhost:1",
        ] {
            assert!(with(field, good).is_empty(), "{field} {good}");
        }
        for bad in [
            "http://api.zoom.us",
            "http://10.0.0.5:4010",
            "ftp://127.0.0.1",
            "nope",
        ] {
            assert!(
                with(field, bad)
                    .iter()
                    .any(|p| p.contains(&format!("integrations.zoom.{field}"))),
                "{field} {bad}"
            );
        }
    }
}

#[test]
fn the_github_user_oauth_keys_parse_and_redact() {
    let config: IntegrationsConfig = serde_json::from_value(json!({
        "github": {"app_id": "1", "private_key_path": "k",
                   "client_id": "Iv1.example", "client_secret": "gh-client-very-secret"}
    }))
    .unwrap();
    assert!(config.validate().is_ok());
    assert!(config.check().is_empty());
    let github = config.github.as_ref().unwrap();
    assert_eq!(github.client_id.as_deref(), Some("Iv1.example"));
    assert_eq!(github.oauth_base_url, "https://github.com");
    for text in [
        format!("{config:?}"),
        serde_json::to_string(&config).unwrap(),
    ] {
        assert!(!text.contains("gh-client-very-secret"), "{text}");
    }
}

#[test]
fn the_github_user_oauth_keys_are_optional_and_checked() {
    let bare: IntegrationsConfig =
        serde_json::from_value(json!({"github": {"app_id": "1", "private_key_path": "k"}}))
            .unwrap();
    let github = bare.github.as_ref().unwrap();
    assert!(github.client_id.is_none() && github.client_secret.is_none());
    assert!(bare.validate().is_ok());

    let empty: IntegrationsConfig = serde_json::from_value(
        json!({"github": {"app_id": "1", "private_key_path": "k", "client_id": ""}}),
    )
    .unwrap();
    assert!(empty.validate().is_err());

    let bad_url: IntegrationsConfig = serde_json::from_value(json!({"github": {
        "app_id": "1", "private_key_path": "k", "oauth_base_url": "not a url"}}))
    .unwrap();
    assert!(
        bad_url
            .check()
            .iter()
            .any(|p| p.contains("integrations.github.oauth_base_url"))
    );
}

// ---- `integrations.<provider>` for a provider without a section of its own ----

#[test]
fn a_provider_keyed_entry_is_read_under_its_own_key() {
    let config: IntegrationsConfig = serde_json::from_value(json!({"acme-errors": {
        "base_url": "https://errors.example/api", "product_id": "p1", "token": "tok"}}))
    .unwrap();
    assert!(config.validate().is_ok() && config.check().is_empty());
    let entry = config.provider_config("acme-errors").unwrap();
    assert_eq!(entry.base_url, "https://errors.example/api");
    assert_eq!(entry.product_id, "p1");
    assert!(config.provider_config("acme").is_none());
    let ids: Vec<_> = config
        .provider_configs()
        .map(|(id, _)| id.to_owned())
        .collect();
    assert_eq!(ids, ["acme-errors"]);
}

#[test]
fn a_provider_keyed_entry_gets_the_same_checks_and_unknown_keys_still_fail() {
    let bad: IntegrationsConfig = serde_json::from_value(json!({
        "acme-errors": {"base_url": "not a url", "product_id": "p1"}
    }))
    .unwrap();
    assert!(
        bad.check()
            .iter()
            .any(|p| p.contains("integrations.acme-errors.base_url")),
        "{:?}",
        bad.check()
    );
    // A key that is neither a section nor a provider entry is still refused.
    assert!(serde_json::from_value::<IntegrationsConfig>(json!({"surprise": 1})).is_err());
    assert!(
        serde_json::from_value::<IntegrationsConfig>(
            json!({"acme-errors": {"base_url": "https://x.example", "product_id": "p", "surprise": 1}})
        )
        .is_err()
    );
}

#[test]
fn google_ads_config_defaults_to_googles_endpoints_and_needs_both_halves_of_the_client() {
    let check = |ads: serde_json::Value| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"google_ads": ads}))
            .unwrap()
            .check()
    };
    let ok: IntegrationsConfig = serde_json::from_value(json!({"google_ads": {
        "client_id": "id.apps.example", "client_secret": "very-secret-ads"}}))
    .unwrap();
    let ads = ok.google_ads.as_ref().unwrap();
    assert_eq!(ads.api_base_url, "https://googleads.googleapis.com");
    assert_eq!(ads.token_url, "https://oauth2.googleapis.com/token");
    assert!(ok.check().is_empty());
    assert!(ok.validate().is_ok());
    // The secret never prints.
    assert!(!format!("{ok:?}").contains("very-secret-ads"));
    assert!(
        !serde_json::to_string(&ok)
            .unwrap()
            .contains("very-secret-ads")
    );
    // No client at all is valid (the provider is then not configured).
    assert!(check(json!({})).is_empty());
    for half in [json!({"client_id": "x"}), json!({"client_secret": "s"})] {
        assert!(
            check(half)
                .iter()
                .any(|p| p.contains("integrations.google_ads")),
            "set together"
        );
    }
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"google_ads": {"surprise": 1}}))
            .is_err()
    );
}

#[test]
fn google_ads_config_rejects_remote_http_urls() {
    let with = |field: &str, url: &str| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"google_ads": {
            "client_id": "c", "client_secret": "s", field: url}}))
        .unwrap()
        .check()
    };
    for field in ["api_base_url", "token_url"] {
        for good in [
            "https://googleads.googleapis.com",
            "http://127.0.0.1:4010",
            "http://localhost:1",
        ] {
            assert!(with(field, good).is_empty(), "{field} {good}");
        }
        for bad in [
            "http://googleads.googleapis.com",
            "http://10.0.0.5:4010",
            "ftp://127.0.0.1",
            "nope",
        ] {
            assert!(
                with(field, bad)
                    .iter()
                    .any(|p| p.contains(&format!("integrations.google_ads.{field}"))),
                "{field} {bad}"
            );
        }
    }
}

#[test]
fn linkedin_ads_config_validates_urls_and_credential_pair() {
    let check = |section: serde_json::Value| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"linkedin_ads": section}))
            .unwrap()
            .check()
    };
    assert!(check(json!({})).is_empty(), "defaults are https");
    assert!(
        check(
            json!({"base_url": "http://127.0.0.1:4010", "token_url": "http://localhost:4011/t",
            "client_id": "id-1", "client_secret": "s-1"})
        )
        .is_empty()
    );
    for bad in [
        json!({"base_url": "http://api.linkedin.example"}),
        json!({"token_url": "http://10.0.0.5/t"}),
        json!({"client_id": "only-id"}),
        json!({"client_secret": "only-secret"}),
    ] {
        assert!(
            check(bad.clone())
                .iter()
                .any(|p| p.contains("integrations.linkedin_ads")),
            "{bad}"
        );
    }
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"linkedin_ads": {"nope": 1}})).is_err(),
        "unknown keys are refused"
    );
}

#[test]
fn digitalocean_is_a_named_section_not_a_acme_entry() {
    let config: IntegrationsConfig = serde_json::from_value(json!({
        "digitalocean": {"client_id": "do-id.example", "client_secret": "do-secret-shh"}
    }))
    .unwrap();
    // It is read as its own section: no product id is asked for, and it is not a provider entry.
    assert!(
        config.validate().is_ok() && config.check().is_empty(),
        "{:?}",
        config.check()
    );
    assert_eq!(config.provider_configs().count(), 0);
    assert!(config.provider_config("digitalocean").is_none());
    let section = config.digitalocean.as_ref().expect("a named field");
    assert_eq!(section.client_id.as_deref(), Some("do-id.example"));
    assert_eq!(section.scopes, ["read", "write"]);
    assert_eq!(
        section.auth_url,
        "https://cloud.digitalocean.com/v1/oauth/authorize"
    );
    assert_eq!(
        section.token_url,
        "https://cloud.digitalocean.com/v1/oauth/token"
    );
    assert_eq!(
        section.revoke_url,
        "https://cloud.digitalocean.com/v1/oauth/revoke"
    );
    assert_eq!(section.api_base_url, "https://api.digitalocean.com/v2");
    let shown = format!("{config:?}{}", serde_json::to_string(&config).unwrap());
    assert!(!shown.contains("do-secret-shh"), "the secret is redacted");

    // Without the section nothing changes.
    let plain: IntegrationsConfig = serde_json::from_value(json!({})).unwrap();
    assert!(plain.digitalocean.is_none());
    assert!(plain.check().is_empty());
    // Unknown keys of the section are refused.
    assert!(
        serde_json::from_value::<IntegrationsConfig>(json!({"digitalocean": {"nope": 1}})).is_err()
    );
}

#[test]
fn digitalocean_config_needs_both_halves_of_the_client_and_https_unless_loopback() {
    let check = |section: serde_json::Value| -> Vec<String> {
        serde_json::from_value::<IntegrationsConfig>(json!({"digitalocean": section}))
            .unwrap()
            .check()
    };
    assert!(
        check(json!({})).is_empty(),
        "neither half is fine: not configured"
    );
    assert!(
        check(json!({
            "client_id": "id", "client_secret": "s",
            "scopes": ["droplet:create", "droplet:read"],
            "auth_url": "http://127.0.0.1:4010/v1/oauth/authorize",
            "token_url": "http://localhost:4010/v1/oauth/token",
            "revoke_url": "http://127.0.0.1:4010/v1/oauth/revoke",
            "api_base_url": "http://127.0.0.1:4010/v2"
        }))
        .is_empty()
    );
    for bad in [
        json!({"client_id": "only-id"}),
        json!({"client_secret": "only-secret"}),
        json!({"auth_url": "http://cloud.digitalocean.example/authorize"}),
        json!({"token_url": "http://10.0.0.5/token"}),
        json!({"revoke_url": "http://10.0.0.5/revoke"}),
        json!({"api_base_url": "http://api.digitalocean.example/v2"}),
    ] {
        assert!(
            check(bad.clone())
                .iter()
                .any(|p| p.contains("integrations.digitalocean")),
            "{bad}"
        );
    }
}
