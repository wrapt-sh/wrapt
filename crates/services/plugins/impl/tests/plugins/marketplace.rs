//! The marketplace service (PL3b T4, ADR-0115 section 5): preview, add, list, get, plugin
//! catalog, refresh and remove against local git fixtures and a real database. No network. Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::json;
use sqlx::Row;
use support::World;
use support::market::{Fixture, IndexOpts, Release, Tag};
use wrapt_core::HasErrorCode;
use wrapt_plugins_api::{
    AddMarketplace, MarketplaceSource, MarketplaceTrust, MarketplacesService, PluginsError,
    RefreshMarketplace,
};

fn world_code(e: &PluginsError) -> &'static str {
    e.module_code().unwrap_or("none")
}

fn source(url: &str) -> MarketplaceSource {
    MarketplaceSource {
        url: url.to_owned(),
        ref_name: None,
        subdir: None,
    }
}

fn add(url: &str, fingerprints: &[&str], unsigned: bool) -> AddMarketplace {
    AddMarketplace {
        url: url.to_owned(),
        ref_name: None,
        subdir: None,
        approved_fingerprints: fingerprints.iter().map(|s| (*s).to_owned()).collect(),
        accept_unsigned: unsigned,
    }
}

async fn local_world() -> World {
    let w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

/// A signed marketplace with one tagged content plugin; returns the fixture and the index opts.
fn signed_market() -> (Fixture, IndexOpts) {
    let (fx, opts, _) = signed_market_with_release();
    (fx, opts)
}

fn signed_market_with_release() -> (Fixture, IndexOpts, support::market::Released) {
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let opts = IndexOpts::signed("example-market", &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&v1])]);
    (fx, opts, v1)
}

async fn count(w: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn preview_shows_keys_with_fingerprints_and_plugins_and_writes_nothing() {
    let w = local_world().await;
    let (fx, _) = signed_market();
    let p = w
        .plugins
        .marketplace_preview(&w.admin(), source(&fx.market_url()))
        .await
        .unwrap();
    assert_eq!(p.id, "example-market");
    assert!(p.signed && p.local);
    assert_eq!(p.keys.len(), 1);
    assert_eq!(p.keys[0].fingerprint, fx.key.fingerprint);
    assert_eq!(p.plugins.len(), 1);
    assert_eq!(p.plugins[0].id, "acme-theme");
    assert_eq!(p.plugins[0].latest_version.as_deref(), Some("1.0.0"));
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.marketplace").await,
        1
    );
    assert!(w.audit_actions().await.is_empty());
}

#[tokio::test]
async fn add_refuses_keys_the_admin_did_not_approve() {
    let w = local_world().await;
    let (fx, _) = signed_market();
    for approved in [vec![], vec![fx.other_key.fingerprint.as_str()]] {
        let e = w
            .plugins
            .marketplace_add(&w.admin(), add(&fx.market_url(), &approved, false))
            .await
            .unwrap_err();
        assert_eq!(world_code(&e), "marketplace_keys_not_approved");
    }
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.marketplace").await,
        1
    );
}

#[tokio::test]
async fn add_refuses_an_unsigned_index_without_accept_unsigned() {
    let w = local_world().await;
    let fx = Fixture::new();
    let v = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::None));
    fx.publish(
        &IndexOpts::unsigned("example-market"),
        vec![fx.entry(&[&v])],
    );
    let e = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &[], false))
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "marketplace_keys_not_approved");
    let m = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &[], true))
        .await
        .unwrap();
    assert_eq!(m.trust, MarketplaceTrust::Unverified);
    assert!(!m.signed && m.keys.is_empty());
}

#[tokio::test]
async fn add_stores_keys_index_commit_and_trust_of_a_signed_marketplace() {
    let w = local_world().await;
    let (fx, _) = signed_market();
    let m = w
        .plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    assert_eq!(m.id, "example-market");
    assert_eq!(m.trust, MarketplaceTrust::Verified);
    assert!(m.signed && m.local);
    assert_eq!(m.plugin_count, 1);
    assert_eq!(m.keys[0].fingerprint, fx.key.fingerprint);
    let head = support::market::sh(&fx.market_repo, "git", &["rev-parse", "HEAD"]);
    assert_eq!(m.index_commit.as_deref(), Some(head.as_str()));
    let row = sqlx::query(
        "SELECT trust, keys, signed, index, index_commit FROM plugins.marketplace WHERE id = 'example-market'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("trust"), "verified");
    assert_eq!(
        row.get::<serde_json::Value, _>("keys"),
        json!([fx.key.public.clone()])
    );
    assert_eq!(
        row.get::<serde_json::Value, _>("index")["plugins"][0]["id"],
        "acme-theme"
    );
    // The reads see it, after the official one and the plugins of the build.
    let list = w.plugins.marketplace_list(&w.member()).await.unwrap();
    assert_eq!(
        list.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
        vec!["wrapt-official", "first-party", "example-market"]
    );
    assert_eq!(list[1].trust, MarketplaceTrust::FirstParty);
    assert_eq!(
        w.plugins
            .marketplace_get(&w.member(), "example-market")
            .await
            .unwrap()
            .name,
        "Marketplace example-market"
    );
}

#[tokio::test]
async fn add_refuses_a_bad_signature_a_missing_signature_and_taken_ids() {
    let w = local_world().await;
    // Signed by a key the index does not list: the listed key is what the admin approved.
    let fx = Fixture::new();
    let v = fx.release(Release::content("acme-theme", "1.0.0"));
    let mut opts = IndexOpts::signed("example-market", &fx.key);
    opts.sign_with = Some(fx.other_key.clone());
    fx.publish(&opts, vec![fx.entry(&[&v])]);
    let e = w
        .plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_invalid");
    // Tampered after signing.
    let mut opts = IndexOpts::signed("example-market", &fx.key);
    opts.tamper_after_signing = true;
    fx.publish(&opts, vec![fx.entry(&[&v])]);
    let e = w
        .plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_invalid");
    // Lists a key but ships no signature.
    let mut opts = IndexOpts::signed("example-market", &fx.key);
    opts.sign_with = None;
    fx.publish(&opts, vec![fx.entry(&[&v])]);
    let e = w
        .plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_missing");
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.marketplace").await,
        1
    );

    // A good one, then the same id again, from another repository: taken.
    let opts = IndexOpts::signed("example-market", &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&v])]);
    let approve = [fx.key.fingerprint.as_str()];
    w.plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    let again = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap_err();
    assert_eq!(world_code(&again), "marketplace_id_taken");
    // The reserved id and the first-party id.
    for id in ["wrapt", "first-party"] {
        let other = Fixture::new();
        other.publish(&IndexOpts::unsigned(id), vec![]);
        let e = w
            .plugins
            .marketplace_add(&w.admin(), add(&other.market_url(), &[], true))
            .await
            .unwrap_err();
        assert!(
            matches!(world_code(&e), "index_invalid" | "marketplace_id_taken"),
            "{id}: {e:?}"
        );
    }
}

#[tokio::test]
async fn a_local_source_is_refused_unless_the_instance_allows_it() {
    let w = World::new().await;
    let (fx, _) = signed_market();
    let e = w
        .plugins
        .marketplace_preview(&w.admin(), source(&fx.market_url()))
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "source_not_allowed");
    let e = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &[], true))
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "source_not_allowed");
    for url in [
        "-oProxyCommand=x",
        "ext::sh -c id",
        "http://git.example/x.git",
    ] {
        let e = w
            .plugins
            .marketplace_preview(&w.admin(), source(url))
            .await
            .unwrap_err();
        assert_eq!(world_code(&e), "source_not_allowed", "{url}");
    }
}

#[tokio::test]
async fn add_reads_the_named_ref_and_the_index_subdirectory() {
    let w = local_world().await;
    let fx = Fixture::new();
    let v = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::None));
    let mut opts = IndexOpts::unsigned("example-market");
    opts.subdir = "market".into();
    fx.publish(&opts, vec![fx.entry(&[&v])]);
    support::market::sh(&fx.market_repo, "git", &["branch", "stable"]);
    // The default branch moves on; `stable` keeps the first index.
    fx.publish(&opts, vec![]);
    let m = w
        .plugins
        .marketplace_add(
            &w.admin(),
            AddMarketplace {
                url: fx.market_url(),
                ref_name: Some("stable".into()),
                subdir: Some("market".into()),
                approved_fingerprints: vec![],
                accept_unsigned: true,
            },
        )
        .await
        .unwrap();
    assert_eq!(m.plugin_count, 1);
    assert_eq!(m.ref_name.as_deref(), Some("stable"));
    assert_eq!(m.subdir, "market");
    // A missing index is its own refusal.
    let e = w
        .plugins
        .marketplace_preview(&w.admin(), source(&fx.plugin_url()))
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_missing");
}

#[tokio::test]
async fn the_plugin_catalog_lists_versions_newest_first_with_installed_and_compatible() {
    let w = local_world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let v2 = fx.release(Release::content("acme-theme", "1.1.0"));
    let v3 = fx.release(Release::content("acme-theme", "2.0.0").compat(">=2.0.0-0"));
    let v4 = fx.release(Release::content("acme-theme", "1.2.0").yanked());
    let opts = IndexOpts::signed("example-market", &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&v1, &v2, &v3, &v4])]);
    w.plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    // The plugin from this marketplace is installed at 1.0.0 (a fixture row; install is B2b).
    sqlx::raw_sql(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-theme', 'example-market', 'content', 'skin', '1.0.0')",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    let plugins = w
        .plugins
        .marketplace_plugins(&w.member(), "example-market")
        .await
        .unwrap()
        .items;
    let p = &plugins[0];
    assert_eq!(p.latest_version.as_deref(), Some("1.1.0"));
    assert_eq!(p.installed_version.as_deref(), Some("1.0.0"));
    assert_eq!(p.update.as_deref(), Some("1.1.0"));
    let seen: Vec<(&str, bool, bool)> = p
        .versions
        .iter()
        .map(|v| (v.version.as_str(), v.yanked, v.compatible))
        .collect();
    assert_eq!(
        seen,
        vec![
            ("2.0.0", false, false),
            ("1.2.0", true, true),
            ("1.1.0", false, true),
            ("1.0.0", false, true)
        ]
    );
    assert_eq!(
        w.plugins
            .marketplace_plugins(&w.admin(), "nope")
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
}

/// What is there already decides what the page offers.
#[tokio::test]
async fn the_list_says_what_can_be_updated_and_what_is_taken() {
    let w = local_world().await;
    let fx = Fixture::new();
    let old = fx.release(Release::content("acme-theme", "1.0.0"));
    let new = fx.release(Release::content("acme-theme", "1.1.0"));
    let opts = IndexOpts::signed("example-market", &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&old, &new])]);
    let keys = [fx.key.fingerprint.as_str()];
    let added = add(&fx.market_url(), &keys, false);
    w.plugins.marketplace_add(&w.admin(), added).await.unwrap();
    let cases = [
        // from, tier, version, state -> installed, update, taken by
        (
            ("example-market", "content", "1.0.0", "enabled"),
            (Some("1.0.0"), Some("1.1.0"), None),
        ),
        (
            ("example-market", "content", "1.1.0", "enabled"),
            (Some("1.1.0"), None, None),
        ),
        // A test version that is newer than the newest release is not taken back.
        (
            ("example-market", "content", "1.2.0-rc.1", "disabled"),
            (Some("1.2.0-rc.1"), None, None),
        ),
        (
            ("example-market", "content", "1.0.0", "maintenance"),
            (Some("1.0.0"), None, None),
        ),
        // A part of this build, and a program that is gone.
        (
            ("first-party", "native", "0.1.0", "enabled"),
            (None, None, Some("first-party")),
        ),
        (
            ("example-market", "process", "1.0.0", "purged"),
            (None, None, None),
        ),
    ];
    for ((from, tier, version, state), expected) in cases {
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
             VALUES ('acme-theme', $1, $2, 'skin', $3, $4) ON CONFLICT (id) DO UPDATE SET \
             marketplace_id = $1, tier = $2, installed_version = $3, state = $4",
        )
        .bind(from)
        .bind(tier)
        .bind(version)
        .bind(state)
        .execute(w.test.admin())
        .await
        .unwrap();
        let list = w
            .plugins
            .marketplace_plugins(&w.admin(), "example-market")
            .await
            .unwrap();
        let p = &list.items[0];
        let seen = (
            p.installed_version.as_deref(),
            p.update.as_deref(),
            p.taken_by.as_deref(),
        );
        assert_eq!(seen, expected, "{from} {tier} {version} {state}");
    }
}

#[tokio::test]
async fn refresh_with_a_tampered_index_leaves_the_stored_index_untouched() {
    let w = local_world().await;
    let (fx, opts) = signed_market();
    w.plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    let before: serde_json::Value =
        sqlx::query_scalar("SELECT index FROM plugins.marketplace WHERE id = 'example-market'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    let mut tampered = opts.clone();
    tampered.tamper_after_signing = true;
    fx.publish(&tampered, vec![]);
    let e = w
        .plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_invalid");
    // The signature was removed on a signed marketplace.
    let mut unsigned = opts.clone();
    unsigned.sign_with = None;
    fx.publish(&unsigned, vec![]);
    let e = w
        .plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_missing");
    let after: serde_json::Value =
        sqlx::query_scalar("SELECT index FROM plugins.marketplace WHERE id = 'example-market'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(before, after);
}

#[tokio::test]
async fn refresh_applies_a_new_signed_index() {
    let w = local_world().await;
    let (fx, opts, v1) = signed_market_with_release();
    w.plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    let v2 = fx.release(Release::content("acme-extra", "0.1.0"));
    let commit = fx.publish(&opts, vec![fx.entry(&[&v1]), fx.entry(&[&v2])]);
    let m = w
        .plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap();
    assert_eq!(m.plugin_count, 2);
    assert_eq!(m.index_commit.as_deref(), Some(commit.as_str()));
    assert!(m.refreshed_at.is_some());
}

#[tokio::test]
async fn refresh_with_changed_keys_needs_approval_and_a_signature_by_a_stored_key() {
    let w = local_world().await;
    let (fx, opts) = signed_market();
    w.plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    // The new index lists the second key as well, and the old key signed it.
    let mut rotated = opts.clone();
    rotated.listed_keys = vec![fx.key.public.clone(), fx.other_key.public.clone()];
    fx.publish(&rotated, vec![]);
    let e = w
        .plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "marketplace_keys_changed");
    let PluginsError::Refused { details, .. } = &e else {
        panic!("{e:?}")
    };
    let shown = details.as_ref().unwrap()["fingerprints"]
        .as_array()
        .unwrap()
        .len();
    assert_eq!(shown, 2);
    assert_eq!(e.error_code().status(), 409);
    // Nothing changed.
    let keys: serde_json::Value =
        sqlx::query_scalar("SELECT keys FROM plugins.marketplace WHERE id = 'example-market'")
            .fetch_one(w.test.admin())
            .await
            .unwrap();
    assert_eq!(keys.as_array().unwrap().len(), 1);
    // An approval of only part of the new set is not enough.
    let e = w
        .plugins
        .marketplace_refresh(
            &w.admin(),
            "example-market",
            RefreshMarketplace {
                approved_fingerprints: vec![fx.key.fingerprint.clone()],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "marketplace_keys_changed");
    // The full new set applies.
    let m = w
        .plugins
        .marketplace_refresh(
            &w.admin(),
            "example-market",
            RefreshMarketplace {
                approved_fingerprints: vec![
                    fx.key.fingerprint.clone(),
                    fx.other_key.fingerprint.clone(),
                ],
            },
        )
        .await
        .unwrap();
    assert_eq!(m.keys.len(), 2);

    // An index signed by a key the marketplace does not hold is refused outright, even when it
    // lists that key: the stored keys verify, not the proposed ones.
    let w2 = local_world().await;
    let (fx2, opts2) = signed_market();
    w2.plugins
        .marketplace_add(
            &w2.admin(),
            add(&fx2.market_url(), &[&fx2.key.fingerprint], false),
        )
        .await
        .unwrap();
    let mut hijack = opts2.clone();
    hijack.listed_keys = vec![fx2.other_key.public.clone()];
    hijack.sign_with = Some(fx2.other_key.clone());
    fx2.publish(&hijack, vec![]);
    let e = w2
        .plugins
        .marketplace_refresh(
            &w2.admin(),
            "example-market",
            RefreshMarketplace {
                approved_fingerprints: vec![fx2.other_key.fingerprint.clone()],
            },
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "index_signature_invalid");
}

#[tokio::test]
async fn refresh_refuses_a_republished_version() {
    let w = local_world().await;
    let (fx, opts, v1) = signed_market_with_release();
    w.plugins
        .marketplace_add(
            &w.admin(),
            add(&fx.market_url(), &[&fx.key.fingerprint], false),
        )
        .await
        .unwrap();
    // A fixture row: acme-theme 1.0.0 was installed with these bytes (install is B2b).
    sqlx::raw_sql(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-theme', 'example-market', 'content', 'skin', '1.0.0'); \
         INSERT INTO plugins.plugin_version (plugin_id, version, sha256) \
         VALUES ('acme-theme', '1.0.0', repeat('0', 64))",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    // The index's 1.0.0 has other bytes than the recorded ones.
    fx.publish(&opts, vec![fx.entry(&[&v1])]);
    let e = w
        .plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "version_republished");
}

#[tokio::test]
async fn remove_follows_the_in_use_rules_and_keeps_provenance() {
    let w = local_world().await;
    let (fx, _) = signed_market();
    let approve = [fx.key.fingerprint.as_str()];
    // Nothing installed: the pending builds go. The row is hidden, because of the index's number.
    w.plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO plugins.pending_build (plugin_id, version, marketplace_id, \"commit\", sha256) \
         VALUES ('acme-native', '1.0.0', 'example-market', repeat('a', 40), repeat('b', 64))",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    w.plugins
        .marketplace_remove(&w.admin(), "example-market")
        .await
        .unwrap();
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.marketplace WHERE id = 'example-market' AND removed_at IS NULL"
        )
        .await,
        0
    );
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.pending_build").await,
        0
    );

    // Installed and in maintenance: refused.
    w.plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    sqlx::raw_sql(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-theme', 'example-market', 'content', 'skin', '1.0.0')",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    for state in ["enabled", "maintenance"] {
        sqlx::query("UPDATE plugins.plugin SET state = $1 WHERE id = 'acme-theme'")
            .bind(state)
            .execute(w.test.admin())
            .await
            .unwrap();
        let e = w
            .plugins
            .marketplace_remove(&w.admin(), "example-market")
            .await
            .unwrap_err();
        assert_eq!(world_code(&e), "marketplace_in_use", "{state}");
    }

    // Only a purged plugin remains: the row is kept, hidden.
    sqlx::query("UPDATE plugins.plugin SET state = 'purged' WHERE id = 'acme-theme'")
        .execute(w.test.admin())
        .await
        .unwrap();
    w.plugins
        .marketplace_remove(&w.admin(), "example-market")
        .await
        .unwrap();
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.marketplace WHERE id = 'example-market' AND removed_at IS NOT NULL"
        )
        .await,
        1
    );
    assert_eq!(
        w.plugins.marketplace_list(&w.admin()).await.unwrap().len(),
        2
    );
    assert_eq!(
        w.plugins
            .marketplace_get(&w.admin(), "example-market")
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
    assert_eq!(
        w.plugins
            .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
    // The same id from another URL is taken; from the same URL it comes back.
    let other = Fixture::new();
    let v = other.release(Release::content("acme-theme", "1.0.0"));
    let o = IndexOpts::signed("example-market", &other.key);
    other.publish(&o, vec![other.entry(&[&v])]);
    let e = w
        .plugins
        .marketplace_add(
            &w.admin(),
            add(&other.market_url(), &[&other.key.fingerprint], false),
        )
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "marketplace_id_taken");
    let back = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    assert_eq!(back.id, "example-market");
    assert_eq!(
        w.plugins.marketplace_list(&w.admin()).await.unwrap().len(),
        3
    );
    // The first-party marketplace is never removed.
    let e = w
        .plugins
        .marketplace_remove(&w.admin(), "first-party")
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "first_party_managed");
}

#[tokio::test]
async fn every_action_is_audited_and_a_refusal_records_its_code() {
    let w = local_world().await;
    let (fx, opts) = signed_market();
    let approve = [fx.key.fingerprint.as_str()];
    let e = w
        .plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &[], false))
        .await
        .unwrap_err();
    assert_eq!(world_code(&e), "marketplace_keys_not_approved");
    w.plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    fx.publish(&opts, vec![]);
    w.plugins
        .marketplace_refresh(&w.admin(), "example-market", RefreshMarketplace::default())
        .await
        .unwrap();
    w.plugins
        .marketplace_remove(&w.admin(), "example-market")
        .await
        .unwrap();
    assert_eq!(
        w.audit_actions().await,
        vec![
            "plugins.refused",
            "plugins.marketplace_add",
            "plugins.marketplace_refresh",
            "plugins.marketplace_remove"
        ]
    );
    // The refusal's record carries the code and the action, not the URL.
    let refused = sqlx::query_scalar::<_, serde_json::Value>(
        "SELECT details FROM audit.entry WHERE action = 'plugins.refused'",
    )
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(refused["code"], "marketplace_keys_not_approved");
    assert_eq!(refused["action"], "marketplace_add");
    let added = w.audit_details("plugins.marketplace_add").await;
    assert_eq!(added["marketplace"], "example-market");
    assert_eq!(added["trust"], "verified");
    assert!(!added.to_string().contains(&fx.market_url()));
}

#[tokio::test]
async fn only_admins_change_marketplaces_and_agents_never_do() {
    let w = local_world().await;
    let (fx, _) = signed_market();
    let approve = [fx.key.fingerprint.as_str()];
    w.plugins
        .marketplace_add(&w.admin(), add(&fx.market_url(), &approve, false))
        .await
        .unwrap();
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.plugins
                .marketplace_preview(&cx, source(&fx.market_url()))
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            w.plugins
                .marketplace_add(&cx, add(&fx.market_url(), &approve, false))
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            w.plugins
                .marketplace_refresh(&cx, "example-market", RefreshMarketplace::default())
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            w.plugins
                .marketplace_remove(&cx, "example-market")
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
    }
    // Reads: a member and an agent (like `plugins.list`); a guest not.
    assert!(w.plugins.marketplace_list(&w.member()).await.is_ok());
    assert!(w.plugins.marketplace_list(&w.agent()).await.is_ok());
    assert_eq!(
        w.plugins.marketplace_list(&w.guest()).await.unwrap_err(),
        PluginsError::Forbidden
    );
}

#[test]
fn refusals_map_to_the_statuses_of_the_plan() {
    let status = |code: &'static str| {
        PluginsError::Refused {
            code,
            message: String::new(),
            details: None,
        }
        .error_code()
        .status()
    };
    assert_eq!(status("hash_mismatch"), 409);
    assert_eq!(status("tag_unsigned"), 409);
    assert_eq!(status("index_invalid"), 422);
    assert_eq!(status("manifest_invalid"), 422);
    assert_eq!(status("archive_too_large"), 413);
    // `ErrorCode` has no 502 yet: a failed fetch is answered 503 until it has.
    assert_eq!(status("fetch_failed"), 503);
    assert_eq!(status("tool_missing"), 503);
}
