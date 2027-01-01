//! The number of an index: a server that knows a list does not go back to an older one, and a
//! release can say which list is the oldest that counts. Local git fixtures with keys of the test
//! and a real database. Needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use support::World;
use support::market::{Fixture, IndexOpts, Release, Signer, keygen};
use wrapt_plugins::{Checkpoint, OfficialMarketplace};
use wrapt_plugins_api::{
    AddMarketplace, MarketplaceSource, MarketplaceTrust, MarketplaceView, MarketplacesService,
    PluginsError, RefreshMarketplace,
};

use crate::official::{
    OFFICIAL, build_with, code, has_a_plugin, new_repository, offered, official, plan, signed_with,
    started,
};

const ADDED: &str = "example-market";

async fn refresh(w: &World, id: &str) -> Result<MarketplaceView, PluginsError> {
    w.plugins
        .marketplace_refresh(&w.admin(), id, RefreshMarketplace::default())
        .await
}

/// Adds the marketplace of `fx` with these keys approved; none adds an unsigned one.
async fn add(w: &World, fx: &Fixture, keys: &[&Signer]) -> Result<MarketplaceView, PluginsError> {
    let input = AddMarketplace {
        url: fx.market_url(),
        ref_name: None,
        subdir: None,
        approved_fingerprints: keys.iter().map(|k| k.fingerprint.clone()).collect(),
        accept_unsigned: keys.is_empty(),
    };
    w.plugins.marketplace_add(&w.admin(), input).await
}

async fn remove(w: &World) {
    w.plugins
        .marketplace_remove(&w.admin(), ADDED)
        .await
        .unwrap();
    let all = w.plugins.marketplace_list(&w.admin()).await.unwrap();
    assert!(all.iter().all(|m| m.id != ADDED));
}

async fn local_world() -> World {
    let w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

/// The entry of one plugin, so that an index differs from an empty one.
fn theme(fx: &Fixture) -> Value {
    let release = Release::content("acme-theme", "1.0.0").repo(&new_repository());
    fx.entry(&[&fx.release(release)])
}

fn facts(e: &PluginsError) -> (&'static str, Value) {
    let PluginsError::Refused { details, .. } = e else {
        panic!("{e:?}")
    };
    (code(e), details.clone().unwrap_or_default())
}

fn older(found: u64, known: u64) -> (&'static str, Value) {
    ("index_older", json!({"found": found, "known": known}))
}

fn reused(serial: u64) -> (&'static str, Value) {
    ("index_number_reused", json!({"serial": serial}))
}

/// What holds for every marketplace with a signature.
async fn the_number_only_goes_up(w: &World, fx: &Fixture, opts: &IndexOpts) {
    let plugins = vec![theme(fx)];
    let fifth = fx.publish(&opts.serial(5), plugins.clone());
    let m = refresh(w, &opts.id).await.unwrap();
    assert_eq!((m.serial, m.plugin_count), (Some(5), 1));

    // The same again: it was checked, and nothing else changes.
    let again = refresh(w, &opts.id).await.unwrap();
    assert!(again.refreshed_at > m.refreshed_at);
    assert_eq!((again.serial, again.plugin_count), (Some(5), 1));

    fx.publish(&opts.serial(7), plugins);
    let now = refresh(w, &opts.id).await.unwrap();
    assert_eq!(now.serial, Some(7));

    fx.show(&fifth);
    let e = refresh(w, &opts.id).await.unwrap_err();
    assert_eq!(facts(&e), older(5, 7));
    fx.publish(&opts.serial(7), vec![]);
    let e = refresh(w, &opts.id).await.unwrap_err();
    assert_eq!(facts(&e), reused(7));
    fx.publish(&opts.top("serial", Value::Null), vec![]);
    let e = refresh(w, &opts.id).await.unwrap_err();
    assert_eq!(code(&e), "index_invalid");
    assert!(e.to_string().contains("/serial"), "{e}");

    // Nothing of that changed the list, and each refusal is in the audit log.
    let after = w.plugins.marketplace_get(&w.admin(), &opts.id).await;
    let last_check = now.last_check.clone();
    let after = MarketplaceView {
        last_check,
        ..after.unwrap()
    };
    assert_eq!(after, now);
    let refused = w.audit_details("plugins.refused").await;
    assert_eq!(
        refused,
        json!({"action": "marketplace_refresh", "code": "index_invalid"})
    );
}

#[tokio::test]
async fn the_number_of_the_official_index_only_goes_up() {
    let (w, fx) = started().await;
    the_number_only_goes_up(&w, &fx, &signed_with(&fx.key)).await;
}

#[tokio::test]
async fn the_number_of_an_added_signed_index_only_goes_up() {
    let w = local_world().await;
    let fx = Fixture::new();
    let opts = IndexOpts::signed(ADDED, &fx.key);
    fx.publish(&opts.serial(1), vec![]);
    let m = add(&w, &fx, &[&fx.key]).await.unwrap();
    assert_eq!(m.serial, Some(1));
    the_number_only_goes_up(&w, &fx, &opts).await;
}

#[tokio::test]
async fn a_signed_index_without_a_number_cannot_be_added() {
    let w = local_world().await;
    let fx = Fixture::new();
    let opts = IndexOpts::signed(ADDED, &fx.key);
    fx.publish(&opts.top("serial", Value::Null), vec![]);
    let source = MarketplaceSource {
        url: fx.market_url(),
        ref_name: None,
        subdir: None,
    };
    let seen = w.plugins.marketplace_preview(&w.admin(), source).await;
    for e in [
        seen.unwrap_err(),
        add(&w, &fx, &[&fx.key]).await.unwrap_err(),
    ] {
        assert_eq!(code(&e), "index_invalid");
        assert!(e.to_string().contains("/serial"), "{e}");
    }
}

/// Whoever can change an unsigned index can change its number too.
#[tokio::test]
async fn the_number_of_an_unsigned_index_has_no_meaning() {
    let w = local_world().await;
    let fx = Fixture::new();
    let opts = IndexOpts::unsigned(ADDED);
    fx.publish(&opts.serial(5), vec![]);
    let m = add(&w, &fx, &[]).await.unwrap();
    assert_eq!((m.serial, m.trust), (None, MarketplaceTrust::Unverified));
    fx.publish(&opts.serial(3), vec![theme(&fx)]);
    assert_eq!(refresh(&w, ADDED).await.unwrap().plugin_count, 1);
    fx.publish(&opts, vec![]);
    assert_eq!(refresh(&w, ADDED).await.unwrap().plugin_count, 0);
}

/// First who signed it, then how old it is, then what it says.
#[tokio::test]
async fn nothing_is_read_from_an_index_before_it_was_checked() {
    let (w, fx) = started().await;
    let opts = signed_with(&fx.key);
    fx.publish(&opts.serial(7), vec![]);
    refresh(&w, OFFICIAL).await.unwrap();

    let stranger = signed_with(&keygen(fx.dir.path(), "stranger"));
    let wrong = |o: &IndexOpts| o.top("plugins", json!("not a list"));
    fx.publish(&wrong(&stranger.serial(5)), vec![]);
    let e = refresh(&w, OFFICIAL).await.unwrap_err();
    assert_eq!(code(&e), "index_signature_invalid");

    fx.publish(&wrong(&opts.serial(5)), vec![]);
    let e = refresh(&w, OFFICIAL).await.unwrap_err();
    assert_eq!(facts(&e), older(5, 7));

    fx.publish(&wrong(&opts.serial(8)), vec![]);
    let e = refresh(&w, OFFICIAL).await.unwrap_err();
    assert_eq!(code(&e), "index_invalid");
    assert_eq!(official(&w).await.serial, Some(7));
}

// ------------------------------------------------------------ removed and added again

#[tokio::test]
async fn a_marketplace_that_comes_back_with_its_keys_still_has_its_number() {
    let w = local_world().await;
    let fx = Fixture::new();
    let opts = IndexOpts::signed(ADDED, &fx.key);
    fx.publish(&opts.serial(9), vec![]);
    add(&w, &fx, &[&fx.key]).await.unwrap();
    remove(&w).await;
    fx.publish(&opts.serial(8), vec![]);
    let e = add(&w, &fx, &[&fx.key]).await.unwrap_err();
    assert_eq!(facts(&e), older(8, 9));

    // One more key does not change that, because the old one is still approved.
    let both = IndexOpts {
        listed_keys: vec![fx.key.public.clone(), fx.other_key.public.clone()],
        ..opts.clone()
    };
    fx.publish(&both.serial(8), vec![]);
    let e = add(&w, &fx, &[&fx.key, &fx.other_key]).await.unwrap_err();
    assert_eq!(facts(&e), older(8, 9));
    fx.publish(&both.serial(10), vec![]);
    let m = add(&w, &fx, &[&fx.key, &fx.other_key]).await.unwrap();
    assert_eq!(m.serial, Some(10));
}

#[tokio::test]
async fn the_number_belongs_to_the_keys_and_the_address() {
    let w = local_world().await;
    let fx = Fixture::new();
    fx.publish(&IndexOpts::signed(ADDED, &fx.key).serial(900), vec![]);
    add(&w, &fx, &[&fx.key]).await.unwrap();

    // An administrator approves another key: whoever held the first may have signed any number.
    let other = IndexOpts {
        sign_with: Some(fx.key.clone()),
        ..IndexOpts::signed(ADDED, &fx.other_key)
    };
    fx.publish(&other.serial(3), vec![]);
    let approved = RefreshMarketplace {
        approved_fingerprints: vec![fx.other_key.fingerprint.clone()],
    };
    let m = w
        .plugins
        .marketplace_refresh(&w.admin(), ADDED, approved)
        .await
        .unwrap();
    assert_eq!((m.serial, m.keys.len()), (Some(3), 1));

    // The same after it was removed.
    remove(&w).await;
    fx.publish(&IndexOpts::signed(ADDED, &fx.key).serial(2), vec![]);
    let m = add(&w, &fx, &[&fx.key]).await.unwrap();
    assert_eq!(m.serial, Some(2));

    // Another address is another marketplace, and the name is free again.
    remove(&w).await;
    let elsewhere = Fixture::new();
    let theirs = IndexOpts::signed(ADDED, &elsewhere.key);
    elsewhere.publish(&theirs.serial(1), vec![]);
    let m = add(&w, &elsewhere, &[&elsewhere.key]).await.unwrap();
    assert_eq!((m.serial, m.url), (Some(1), elsewhere.market_url()));
}

// ------------------------------------------------------------ the checkpoint of a release

/// The next build: the first key is gone, the spare signs, there is a new spare, and the list that
/// is published now is the oldest that counts.
fn after_a_theft(fx: &Fixture, serial: u64) -> OfficialMarketplace {
    let new = keygen(fx.dir.path(), "new");
    OfficialMarketplace {
        checkpoint: Some(Checkpoint {
            serial,
            sha256: fx.index_sha256(),
        }),
        ..build_with(fx, &[&fx.other_key, &new])
    }
}

/// Lists 11 to 13 that the spare signed, and another one with the number 12.
struct Lists {
    eleventh: String,
    twelfth: String,
    another: String,
    thirteenth: String,
    build: OfficialMarketplace,
}

fn lists(fx: &Fixture) -> Lists {
    let spare = signed_with(&fx.other_key);
    let eleventh = fx.publish(&spare.serial(11), vec![]);
    let another = fx.publish(&spare.serial(12), vec![]);
    let twelfth = fx.publish(&spare.serial(12), vec![theme(fx)]);
    let build = after_a_theft(fx, 12);
    let thirteenth = fx.publish(&spare.serial(13), vec![]);
    Lists {
        eleventh,
        twelfth,
        another,
        thirteenth,
        build,
    }
}

/// Only the list of the checkpoint and newer ones.
async fn the_checkpoint_holds(w: &World, fx: &Fixture, lists: &Lists) {
    let m = official(w).await;
    assert_eq!((m.serial, m.refreshed_at, m.plugin_count), (None, None, 0));
    fx.show(&lists.eleventh);
    let e = refresh(w, OFFICIAL).await.unwrap_err();
    assert_eq!(facts(&e), older(11, 12));
    fx.show(&lists.another);
    let e = refresh(w, OFFICIAL).await.unwrap_err();
    assert_eq!(facts(&e), reused(12));
    for (list, serial) in [(&lists.twelfth, 12), (&lists.thirteenth, 13)] {
        fx.show(list);
        assert_eq!(refresh(w, OFFICIAL).await.unwrap().serial, Some(serial));
    }
}

#[tokio::test]
async fn the_number_of_a_thief_does_not_keep_the_real_list_out() {
    let (mut w, fx) = started().await;
    let lists = lists(&fx);
    fx.publish(&signed_with(&fx.key).serial(900), vec![]);
    assert_eq!(refresh(&w, OFFICIAL).await.unwrap().serial, Some(900));
    w.start_with(lists.build.clone()).await;
    the_checkpoint_holds(&w, &fx, &lists).await;
}

#[tokio::test]
async fn the_checkpoint_counts_in_an_empty_database() {
    let mut w = local_world().await;
    let fx = Fixture::new();
    let lists = lists(&fx);
    w.start_with(lists.build.clone()).await;
    the_checkpoint_holds(&w, &fx, &lists).await;
}

/// The same for a backup that is put back: its list is older than what the release knows.
#[tokio::test]
async fn a_list_older_than_the_checkpoint_is_forgotten_at_the_start() {
    let (mut w, fx) = started().await;
    let spare = signed_with(&fx.other_key);
    fx.publish(&spare.serial(10), vec![theme(&fx)]);
    assert_eq!(refresh(&w, OFFICIAL).await.unwrap().serial, Some(10));
    let lists = lists(&fx);
    // The same keys: the checkpoint alone decides.
    let build = OfficialMarketplace {
        keys: vec![fx.key.public.clone(), fx.other_key.public.clone()],
        ..lists.build.clone()
    };
    w.start_with(build.clone()).await;
    the_checkpoint_holds(&w, &fx, &lists).await;

    // The list of the checkpoint stays, and so does a newer one. Another with its number does not.
    for (list, stays) in [(&lists.another, false), (&lists.twelfth, true)] {
        w.start_with(started_build(&fx)).await;
        sqlx::query("UPDATE plugins.marketplace SET serial = NULL WHERE id = $1")
            .bind(OFFICIAL)
            .execute(w.test.admin())
            .await
            .unwrap();
        fx.show(list);
        refresh(&w, OFFICIAL).await.unwrap();
        w.start_with(build.clone()).await;
        assert_eq!(official(&w).await.serial.is_some(), stays);
    }
    fx.show(&lists.thirteenth);
    refresh(&w, OFFICIAL).await.unwrap();
    w.start_with(build).await;
    assert_eq!(official(&w).await.serial, Some(13));
}

/// The build before the checkpoint.
fn started_build(fx: &Fixture) -> OfficialMarketplace {
    build_with(fx, &[&fx.key, &fx.other_key])
}

// ------------------------------------------------------------ a server that moved

/// The row of an older Wrapt, which comes with a move to a server that runs already: a key that
/// this build does not have checked its list, and it knows nothing of numbers.
#[tokio::test]
async fn a_row_from_an_older_wrapt_with_other_keys_offers_nothing() {
    let (w, fx) = started().await;
    let old = Fixture::new();
    let index = json!({
        "marketplace": {"id": OFFICIAL, "name": "Wrapt"},
        "plugins": [theme(&old)],
    });
    sqlx::query(
        "UPDATE plugins.marketplace SET url = $2, keys = $3, signed = true, index = $4, \
           index_commit = 'abc', refreshed_at = now() WHERE id = $1",
    )
    .bind(OFFICIAL)
    .bind(old.market_url())
    .bind(json!([old.key.public, fx.other_key.public]))
    .bind(index)
    .execute(w.test.admin())
    .await
    .unwrap();
    has_a_plugin(&w).await;
    let m = official(&w).await;
    assert_eq!((m.plugin_count, m.refreshed_at), (0, None));
    assert_eq!(m.url, fx.market_url());
    assert_eq!(offered(&w).await, [""; 0]);
    let e = plan(&w, "acme-theme").await.unwrap_err();
    assert!(matches!(e, PluginsError::NotFound), "{e:?}");
    assert_eq!(w.state_of("acme-theme").await, "enabled");

    fx.publish(&signed_with(&fx.key).serial(1), vec![theme(&fx)]);
    let m = refresh(&w, OFFICIAL).await.unwrap();
    assert_eq!((m.serial, m.plugin_count), (Some(1), 1));
    assert_eq!(offered(&w).await, ["acme-theme"]);
}
