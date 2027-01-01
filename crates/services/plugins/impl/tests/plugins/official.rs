//! The official marketplace is part of the build: its address and its keys come from there and from
//! nowhere else. Local git fixtures with keys of the test and a real database. No network. Needs
//! `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};
use sqlx::Row;
use support::market::{Fixture, IndexOpts, Release, Signer, keygen};
use support::{World, without_keys};
use wrapt_plugin_sdk::marketplace::Marketplace;
use wrapt_plugins::{OfficialMarketplace, official_marketplace};
use wrapt_plugins_api::{
    AddMarketplace, InstallPlan, MarketplaceTrust, MarketplaceUnavailable, MarketplaceView,
    MarketplacesService, PlanRequest, PluginInstallService, PluginState, PluginsError,
    PluginsService, RefreshMarketplace, UpgradeRequest,
};

pub(crate) const OFFICIAL: &str = "wrapt-official";

pub(crate) fn code(e: &PluginsError) -> &'static str {
    e.module_code().unwrap_or("none")
}

/// A build whose official marketplace is the repository of `fx`, with these keys.
pub(crate) fn build_with(fx: &Fixture, keys: &[&Signer]) -> OfficialMarketplace {
    OfficialMarketplace {
        url: fx.market_url(),
        keys: keys.iter().map(|k| k.public.clone()).collect(),
        ..without_keys()
    }
}

/// An index of the official marketplace, signed with `key`. It lists no keys: they are in the build.
pub(crate) fn signed_with(key: &Signer) -> IndexOpts {
    IndexOpts {
        listed_keys: Vec::new(),
        ..IndexOpts::signed(OFFICIAL, key)
    }
}

/// Publishes one plugin and signs the index with `key`.
pub(crate) fn publish(fx: &Fixture, key: &Signer) {
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").repo(&new_repository()));
    fx.publish(&signed_with(key), vec![fx.entry(&[&v1])]);
}

/// Each release gets a repository of its own, because a tag exists once in a repository.
pub(crate) fn new_repository() -> String {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    format!("repo-{}", NEXT.fetch_add(1, Ordering::SeqCst))
}

/// A started build with both keys of the fixture: the one that signs and the spare.
pub(crate) async fn started() -> (World, Fixture) {
    let mut w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key]))
        .await;
    (w, fx)
}

pub(crate) async fn official(w: &World) -> MarketplaceView {
    w.plugins
        .marketplace_get(&w.member(), OFFICIAL)
        .await
        .unwrap()
}

pub(crate) async fn refresh(w: &World) -> Result<MarketplaceView, PluginsError> {
    w.plugins
        .marketplace_refresh(&w.admin(), OFFICIAL, RefreshMarketplace::default())
        .await
}

async fn listed(w: &World) -> Vec<String> {
    let all = w.plugins.marketplace_list(&w.member()).await.unwrap();
    all.into_iter().map(|m| m.id).collect()
}

fn fingerprints(m: &MarketplaceView) -> Vec<&str> {
    m.keys.iter().map(|k| k.fingerprint.as_str()).collect()
}

/// A plugin that came from the marketplace `OFFICIAL` (a row, as the installer leaves it).
pub(crate) async fn has_a_plugin(w: &World) {
    sqlx::query(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('acme-theme', $1, 'content', 'skin', '1.0.0')",
    )
    .bind(OFFICIAL)
    .execute(w.test.admin())
    .await
    .unwrap();
}

pub(crate) async fn offered(w: &World) -> Vec<String> {
    let all = w
        .plugins
        .marketplace_plugins(&w.member(), OFFICIAL)
        .await
        .unwrap();
    all.items.into_iter().map(|p| p.id).collect()
}

pub(crate) async fn plan(w: &World, id: &str) -> Result<InstallPlan, PluginsError> {
    let request = PlanRequest {
        marketplace: OFFICIAL.into(),
        id: id.into(),
        version: None,
    };
    w.plugins.plugin_plan(&w.admin(), request).await
}

async fn rows(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM plugins.marketplace WHERE id = $1")
        .bind(OFFICIAL)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

// ------------------------------------------------------------ the start

#[tokio::test]
async fn the_start_writes_the_official_marketplace_and_contacts_nobody() {
    let mut w = World::new().await;
    let fx = Fixture::new();
    // Nothing answers at this address.
    let build = OfficialMarketplace {
        url: "https://marketplace.example/nobody".to_owned(),
        ..build_with(&fx, &[&fx.key, &fx.other_key])
    };
    w.start_with(build.clone()).await;
    let m = official(&w).await;
    assert_eq!((m.id.as_str(), m.name.as_str()), (OFFICIAL, "Wrapt"));
    assert_eq!(m.url, "https://marketplace.example/nobody");
    assert_eq!(m.trust, MarketplaceTrust::FirstParty);
    assert_eq!(
        fingerprints(&m),
        [&fx.key.fingerprint, &fx.other_key.fingerprint]
    );
    assert_eq!(m.unavailable, None);
    // It was not read yet.
    assert_eq!(
        (m.refreshed_at, m.index_commit, m.plugin_count),
        (None, None, 0)
    );
    assert_eq!(listed(&w).await[0], OFFICIAL);

    // Another start changes nothing.
    w.start_with(build).await;
    let again = official(&w).await;
    assert_eq!(again.added_at, m.added_at);
    assert_eq!(rows(&w).await, 1);
}

// ------------------------------------------------------------ the keys

#[tokio::test]
async fn an_index_signed_with_either_key_is_accepted_and_no_other() {
    let (w, fx) = started().await;
    for key in [&fx.key, &fx.other_key] {
        publish(&fx, key);
        let m = refresh(&w).await.unwrap();
        assert_eq!(m.trust, MarketplaceTrust::FirstParty);
        assert!(m.signed);
        assert_eq!(m.plugin_count, 1);
    }
    let before = official(&w).await;

    let stranger = keygen(fx.dir.path(), "stranger");
    publish(&fx, &stranger);
    let e = refresh(&w).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_invalid");

    let unsigned = IndexOpts {
        sign_with: None,
        ..signed_with(&fx.key)
    };
    fx.publish(&unsigned, vec![]);
    let e = refresh(&w).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_missing");

    let changed = IndexOpts {
        tamper_after_signing: true,
        ..signed_with(&fx.key)
    };
    fx.publish(&changed, vec![]);
    let e = refresh(&w).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_invalid");
    assert_eq!(official(&w).await, before, "the stored index stays");
}

#[tokio::test]
async fn the_keys_that_its_index_lists_have_no_meaning() {
    let (w, fx) = started().await;
    let stranger = keygen(fx.dir.path(), "stranger");
    let lists_a_stranger = IndexOpts {
        listed_keys: vec![stranger.public.clone()],
        ..signed_with(&fx.key)
    };
    fx.publish(&lists_a_stranger, vec![]);
    let m = refresh(&w).await.unwrap();
    assert_eq!(m.trust, MarketplaceTrust::FirstParty);
    assert_eq!(
        fingerprints(&m),
        [&fx.key.fingerprint, &fx.other_key.fingerprint]
    );

    // An administrator cannot approve one either.
    let approved = RefreshMarketplace {
        approved_fingerprints: vec![stranger.fingerprint.clone()],
    };
    let m = w
        .plugins
        .marketplace_refresh(&w.admin(), OFFICIAL, approved)
        .await
        .unwrap();
    assert!(!fingerprints(&m).contains(&stranger.fingerprint.as_str()));
    fx.publish(&signed_with(&stranger), vec![]);
    let e = refresh(&w).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_invalid");
}

#[tokio::test]
async fn what_the_row_says_about_keys_and_address_has_no_meaning() {
    let (w, fx) = started().await;
    let stranger = Fixture::new();
    let theirs = IndexOpts::signed(OFFICIAL, &stranger.key);
    stranger.publish(&theirs, vec![]);
    sqlx::query("UPDATE plugins.marketplace SET url = $2, keys = $3 WHERE id = $1")
        .bind(OFFICIAL)
        .bind(stranger.market_url())
        .bind(json!([stranger.key.public]))
        .execute(w.test.admin())
        .await
        .unwrap();
    publish(&fx, &fx.key);
    let m = refresh(&w).await.unwrap();
    assert_eq!(m.url, fx.market_url());
    assert_eq!(m.plugin_count, 1);
    assert_eq!(
        fingerprints(&m),
        [&fx.key.fingerprint, &fx.other_key.fingerprint]
    );
}

// ------------------------------------------------------------ an administrator

#[tokio::test]
async fn nobody_adds_or_removes_it() {
    let (mut w, fx) = started().await;
    let stranger = Fixture::new();
    stranger.publish(&IndexOpts::unsigned(OFFICIAL), vec![]);
    publish(&fx, &fx.key);
    let add = |url: String| AddMarketplace {
        url,
        ref_name: None,
        subdir: None,
        approved_fingerprints: Vec::new(),
        accept_unsigned: true,
    };
    for url in [stranger.market_url(), fx.market_url()] {
        let e = w
            .plugins
            .marketplace_add(&w.admin(), add(url))
            .await
            .unwrap_err();
        assert_eq!(code(&e), "marketplace_id_taken");
    }
    let e = w
        .plugins
        .marketplace_remove(&w.admin(), OFFICIAL)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "first_party_managed");

    // A build without keys has no row, and the name is still not free.
    w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w.start_with(without_keys()).await;
    let e = w
        .plugins
        .marketplace_add(&w.admin(), add(stranger.market_url()))
        .await
        .unwrap_err();
    assert_eq!(code(&e), "marketplace_id_taken");
    assert_eq!(rows(&w).await, 0);
}

// ------------------------------------------------------------ the next build

#[tokio::test]
async fn a_build_with_one_more_key_keeps_the_index() {
    let (mut w, fx) = started().await;
    publish(&fx, &fx.key);
    let before = refresh(&w).await.unwrap();
    let third = keygen(fx.dir.path(), "third");
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key, &third]))
        .await;
    let m = official(&w).await;
    assert_eq!(m.keys.len(), 3);
    assert_eq!(m.index_commit, before.index_commit);
    assert_eq!((m.plugin_count, m.refreshed_at), (1, before.refreshed_at));
    publish(&fx, &third);
    refresh(&w).await.unwrap();
}

#[tokio::test]
async fn a_build_without_a_key_it_had_forgets_the_index() {
    let (mut w, fx) = started().await;
    publish(&fx, &fx.key);
    refresh(&w).await.unwrap();
    has_a_plugin(&w).await;
    // The first key was stolen: the next build has the spare and a new one.
    let new = keygen(fx.dir.path(), "new");
    w.start_with(build_with(&fx, &[&fx.other_key, &new])).await;
    let m = official(&w).await;
    assert_eq!(
        (m.plugin_count, m.index_commit, m.refreshed_at),
        (0, None, None)
    );
    assert_eq!(m.trust, MarketplaceTrust::FirstParty);
    assert_eq!(w.state_of("acme-theme").await, "enabled");

    let e = refresh(&w).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_invalid");
    publish(&fx, &fx.other_key);
    assert_eq!(refresh(&w).await.unwrap().plugin_count, 1);
}

#[tokio::test]
async fn a_build_with_another_address_reads_from_there() {
    let (mut w, fx) = started().await;
    publish(&fx, &fx.key);
    refresh(&w).await.unwrap();
    let moved = Fixture::new();
    let v1 = moved.release(Release::content("acme-theme", "1.0.0"));
    let v2 = moved.release(Release::content("acme-icons", "1.0.0").repo("icons"));
    // It is the same marketplace, so its numbers go on.
    moved.publish(
        &signed_with(&fx.key).serial(2),
        vec![moved.entry(&[&v1]), moved.entry(&[&v2])],
    );
    w.start_with(build_with(&moved, &[&fx.key, &fx.other_key]))
        .await;
    assert_eq!(official(&w).await.url, moved.market_url());
    assert_eq!(refresh(&w).await.unwrap().plugin_count, 2);
}

// ------------------------------------------------------------ a build without keys

/// Everything that would read or install from it is refused, and says why.
async fn is_unavailable(w: &World, why: MarketplaceUnavailable) {
    let m = official(w).await;
    assert_eq!(m.unavailable, Some(why));
    assert_eq!(m.trust, MarketplaceTrust::FirstParty, "never as unsigned");
    assert!(listed(w).await.contains(&OFFICIAL.to_owned()));
    let e = refresh(w).await.unwrap_err();
    assert_eq!(code(&e), "marketplace_unavailable");
    assert_eq!(offered(w).await, [""; 0]);
    let e = plan(w, "acme-icons").await.unwrap_err();
    assert_eq!(code(&e), "marketplace_unavailable");
}

#[tokio::test]
async fn a_build_without_keys_says_that_it_has_no_official_marketplace() {
    let mut w = World::new().await;
    w.start_with(without_keys()).await;
    is_unavailable(&w, MarketplaceUnavailable::NoKeys).await;
    assert_eq!(
        rows(&w).await,
        0,
        "a row without keys would be an unsigned marketplace"
    );
    let shown = serde_json::to_value(official(&w).await).unwrap();
    assert_eq!(shown["unavailable"], "no_keys");

    // The next version has them.
    let fx = Fixture::new();
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key]))
        .await;
    publish(&fx, &fx.key);
    assert_eq!(refresh(&w).await.unwrap().unavailable, None);
}

#[tokio::test]
async fn a_build_without_keys_keeps_what_is_installed() {
    let (mut w, fx) = started().await;
    publish(&fx, &fx.key);
    let before = refresh(&w).await.unwrap();
    has_a_plugin(&w).await;
    w.start_with(without_keys()).await;
    is_unavailable(&w, MarketplaceUnavailable::NoKeys).await;
    let plugin = w.plugins.get(&w.admin(), "acme-theme").await.unwrap();
    assert_eq!(plugin.state, PluginState::Enabled);
    let update = UpgradeRequest {
        version: None,
        approve: None,
    };
    let e = w
        .plugins
        .plugin_upgrade(&w.admin(), "acme-theme", update)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "marketplace_unavailable");

    // Back to a build with the keys it had.
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key]))
        .await;
    assert_eq!(official(&w).await, before);
}

// ------------------------------------------------------------ a row that is older than all this

/// A marketplace with this id that somebody added by hand before the id was ours. Its index was
/// never signed. It offers a plugin under one of our names and another one.
async fn by_hand(w: &World, fx: &Fixture) {
    let tasks = fx.release(Release::content("tasks", "1.0.0").repo("their-tasks"));
    let icons = fx.release(Release::content("acme-icons", "1.0.0").repo("their-icons"));
    let index: Value = json!({
        "marketplace": {"id": OFFICIAL, "name": "By hand"},
        "plugins": [fx.entry(&[&tasks]), fx.entry(&[&icons])],
    });
    let readable = serde_json::from_value::<Marketplace>(index.clone()).unwrap();
    assert_eq!(readable.plugins.len(), 2);
    sqlx::query(
        "INSERT INTO plugins.marketplace (id, url, trust, name, index, index_commit, refreshed_at) \
         VALUES ($1, $2, 'unverified', 'By hand', $3, 'abc', now())",
    )
    .bind(OFFICIAL)
    .bind(fx.plugin_url())
    .bind(index)
    .execute(w.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn a_row_from_before_is_taken_over_when_nothing_came_from_it() {
    let mut w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    by_hand(&w, &fx).await;
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key]))
        .await;
    let m = official(&w).await;
    assert_eq!((m.name.as_str(), m.url), ("Wrapt", fx.market_url()));
    assert_eq!(m.trust, MarketplaceTrust::FirstParty);
    // What nobody had signed is gone, for the page and for an installation.
    assert_eq!(m.plugin_count, 0);
    assert_eq!(offered(&w).await, [""; 0]);
    let e = plan(&w, "acme-icons").await.unwrap_err();
    assert!(matches!(e, PluginsError::NotFound), "{e:?}");
    publish(&fx, &fx.key);
    refresh(&w).await.unwrap();
    assert_eq!(offered(&w).await, ["acme-theme"]);
}

/// A row that says another key checked its index is as good as none, whoever changed it.
#[tokio::test]
async fn an_index_that_a_strange_key_checked_offers_nothing() {
    let (w, fx) = started().await;
    publish(&fx, &fx.key);
    refresh(&w).await.unwrap();
    plan(&w, "acme-theme").await.unwrap();
    let stranger = keygen(fx.dir.path(), "stranger");
    sqlx::query("UPDATE plugins.marketplace SET keys = $2 WHERE id = $1")
        .bind(OFFICIAL)
        .bind(json!([stranger.public]))
        .execute(w.test.admin())
        .await
        .unwrap();
    assert_eq!(offered(&w).await, [""; 0]);
    let e = plan(&w, "acme-theme").await.unwrap_err();
    assert!(matches!(e, PluginsError::NotFound), "{e:?}");
}

#[tokio::test]
async fn a_plugin_from_a_row_from_before_does_not_become_one_of_ours() {
    let mut w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    by_hand(&w, &fx).await;
    has_a_plugin(&w).await;
    w.start_with(build_with(&fx, &[&fx.key, &fx.other_key]))
        .await;
    is_unavailable(&w, MarketplaceUnavailable::IdTaken).await;
    let row = sqlx::query("SELECT trust, url FROM plugins.marketplace WHERE id = $1")
        .bind(OFFICIAL)
        .fetch_one(w.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("trust"), "unverified");
    assert_eq!(row.get::<String, _>("url"), fx.plugin_url());
    assert_eq!(w.state_of("acme-theme").await, "enabled");
}

// ------------------------------------------------------------ the list

#[tokio::test]
async fn only_a_build_with_plugins_lists_what_is_linked_into_it() {
    let (mut w, _fx) = started().await;
    assert_eq!(listed(&w).await, [OFFICIAL, "first-party"]);
    // A release has the core and none of our other plugins.
    let others = w.catalog.entries().filter(|p| !p.core);
    let others: Vec<String> = others.map(|p| p.id.clone()).collect();
    w.catalog = w.catalog.clone().with_absent(others);
    w.start_with(w.official.clone()).await;
    assert_eq!(listed(&w).await, [OFFICIAL]);
}

/// Every database starts with a row for each of our plugins. Only a build that contains the plugin
/// has it; the others offer its package.
#[tokio::test]
async fn our_plugin_is_offered_where_the_build_does_not_have_it() {
    let (mut w, fx) = started().await;
    let crm = fx.release(Release::content("crm", "1.0.0"));
    fx.publish(&signed_with(&fx.key), vec![fx.entry(&[&crm])]);
    refresh(&w).await.unwrap();
    let taken_by = async |w: &World| {
        let all = w.plugins.marketplace_plugins(&w.member(), OFFICIAL).await;
        let all = all.unwrap().items;
        assert_eq!(all[0].id, "crm");
        assert_eq!(all[0].installed_version, None);
        all[0].taken_by.clone()
    };
    let linked_in = async |w: &World| {
        let usage = w.plugins.marketplace_usage(&w.admin(), "first-party").await;
        usage.unwrap().plugins.iter().any(|p| p.plugin_id == "crm")
    };
    assert_eq!(taken_by(&w).await.as_deref(), Some("first-party"));
    assert!(linked_in(&w).await);

    w.catalog = w.catalog.clone().with_absent(["crm".to_owned()]);
    w.start_with(w.official.clone()).await;
    assert_eq!(taken_by(&w).await, None);
    assert!(!linked_in(&w).await);
}

// ------------------------------------------------------------ the file

#[test]
fn the_file_of_the_repository_names_our_marketplace() {
    let m = official_marketplace().unwrap();
    assert_eq!(m.id, OFFICIAL);
    assert_eq!(m.url, "https://github.com/wrapt-sh/marketplace");
    assert_ne!(m.keys.len(), 1, "no key, or the one that signs and a spare");
}

#[test]
fn the_file_has_no_key_or_at_least_two_different_ones() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (keygen(dir.path(), "a"), keygen(dir.path(), "b"));
    let file = |keys: &[&str]| {
        json!({
            "id": OFFICIAL,
            "name": "Wrapt",
            "url": "https://marketplace.example/wrapt",
            "keys": keys,
        })
    };
    let read = |file: &Value| OfficialMarketplace::parse(&file.to_string());
    assert_eq!(read(&file(&[])).unwrap(), without_keys());
    let both = read(&file(&[&a.public, &b.public])).unwrap();
    assert_eq!(both.keys, [a.public.clone(), b.public.clone()]);

    // The comment behind a key does not make it another key.
    let same = a.public.replace("signer@example.example", "spare");
    assert_ne!(same, a.public);
    for (keys, why) in [
        (vec![a.public.as_str()], "one key"),
        (vec![&a.public, &same], "the same key twice"),
        (vec![&a.public, "no key at all"], "something else"),
    ] {
        assert!(read(&file(&keys)).is_err(), "{why}");
    }
    let mut more = file(&[]);
    more["branch"] = json!("main");
    assert!(read(&more).is_err(), "a field that nobody reads");
}

/// With a key that `ssh-keygen` does not read, a Wrapt could check nothing, ever.
#[test]
fn the_keys_of_the_file_are_whole_and_of_the_kind_we_sign_with() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (keygen(dir.path(), "a"), keygen(dir.path(), "b"));
    let blob = a.public.split(' ').nth(1).unwrap();
    let point = blob.len() - 4;
    let read = |key: &str| {
        let file = json!({
            "id": OFFICIAL,
            "name": "Wrapt",
            "url": "https://marketplace.example/wrapt",
            "keys": [key, b.public],
        });
        OfficialMarketplace::parse(&file.to_string())
    };
    assert!(read(&format!("ssh-ed25519 {blob}")).is_ok());
    for bad in [&blob[..point], &format!("{blob}AAAA")] {
        assert!(read(&format!("ssh-ed25519 {bad}")).is_err(), "{bad}");
    }
    support::market::sh(
        dir.path(),
        "ssh-keygen",
        &["-q", "-t", "ecdsa", "-N", "", "-f", "other"],
    );
    let other = std::fs::read_to_string(dir.path().join("other.pub")).unwrap();
    let why = read(&other).unwrap_err();
    assert!(why.contains("ssh-ed25519"), "{why}");
}

#[test]
fn a_checkpoint_names_one_index() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (keygen(dir.path(), "a"), keygen(dir.path(), "b"));
    let hash = "a".repeat(64);
    let read = |keys: &[&str], checkpoint: Value| {
        let file = json!({
            "id": OFFICIAL,
            "name": "Wrapt",
            "url": "https://marketplace.example/wrapt",
            "keys": keys,
            "checkpoint": checkpoint,
        });
        OfficialMarketplace::parse(&file.to_string())
    };
    let keys = [a.public.as_str(), b.public.as_str()];
    let good = json!({"serial": 12, "sha256": hash});
    let found = read(&keys, good.clone()).unwrap().checkpoint.unwrap();
    assert_eq!((found.serial, found.sha256), (12, hash.clone()));
    assert!(read(&[], good).is_err(), "nobody could have signed it");
    for bad in [
        json!({"serial": 0, "sha256": hash}),
        json!({"serial": 12, "sha256": "abc"}),
        json!({"serial": 12}),
        json!({"serial": 12, "sha256": hash, "until": "2028"}),
    ] {
        assert!(read(&keys, bad.clone()).is_err(), "{bad}");
    }
}
