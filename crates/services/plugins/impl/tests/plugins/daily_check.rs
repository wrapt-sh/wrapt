//! The daily check: it reads the list of every marketplace when it is time, says what it found at
//! the marketplace and at the plugin, and installs nothing. A clock of the test, local git fixtures
//! with keys of the test and a real database. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use support::market::{Fixture, IndexOpts, Release, Signer};
use support::{World, without_keys};
use wrapt_core::{Ctx, Timestamp};
use wrapt_plugins::{ChecksReport, OfficialMarketplace};
use wrapt_plugins_api::{
    AddMarketplace, MarketplaceUnavailable, MarketplaceView, MarketplacesService, PluginView,
    PluginsError, PluginsService, RefreshMarketplace,
};

use crate::newer_index::install;
use crate::official::{
    OFFICIAL, build_with, new_repository, offered, publish, signed_with, started,
};

const ADDED: &str = "example-market";

fn later(w: &World, hours: i64, minutes: i64) {
    let wait = (hours * 60 + minutes) * 60_000_000;
    let then = w.now().as_microsecond() + wait;
    w.clock.set(Timestamp::from_microsecond(then).unwrap());
}

/// What the worker does once an hour.
async fn check(w: &World) -> ChecksReport {
    let cx = Ctx::system("plugins.check_updates", w.clock.clone());
    w.plugins.check_updates(&cx).await.unwrap()
}

/// How many lists were read, and how many of them could not be taken.
fn counts(r: &ChecksReport) -> (usize, usize) {
    (r.read, r.failed)
}

async fn market(w: &World, id: &str) -> MarketplaceView {
    w.plugins.marketplace_get(&w.admin(), id).await.unwrap()
}

/// The code of the problem that the last check of a marketplace had.
async fn problem(w: &World, id: &str) -> Option<String> {
    let last = market(w, id).await.last_check.unwrap();
    last.problem.map(|p| p.code)
}

async fn add(w: &World, fx: &Fixture, id: &str) -> IndexOpts {
    let opts = IndexOpts::signed(id, &fx.key);
    fx.publish(&opts, vec![]);
    let input = AddMarketplace {
        url: fx.market_url(),
        ref_name: None,
        subdir: None,
        approved_fingerprints: vec![fx.key.fingerprint.clone()],
        accept_unsigned: false,
    };
    w.plugins.marketplace_add(&w.admin(), input).await.unwrap();
    opts
}

/// Makes the repository unreachable, or brings it back.
fn reachable(fx: &Fixture, yes: bool) {
    let away = fx.dir.path().join("away");
    let (from, to) = if yes {
        (&away, &fx.market_repo)
    } else {
        (&fx.market_repo, &away)
    };
    std::fs::rename(from, to).unwrap();
}

#[tokio::test]
async fn a_marketplace_is_read_once_a_day_and_an_hour_after_a_failure() {
    let (w, fx) = started().await;
    let opts = signed_with(&fx.key);
    fx.publish(&opts, vec![]);
    assert!(market(&w, OFFICIAL).await.last_check.is_none());
    // It was never read, so it is time.
    assert_eq!(counts(&check(&w).await), (1, 0));
    let first = market(&w, OFFICIAL).await;
    assert_eq!(first.serial, Some(1));
    assert_eq!(first.last_check.unwrap().at, w.now());

    fx.publish(&opts, vec![]);
    later(&w, 23, 59);
    assert_eq!(counts(&check(&w).await), (0, 0));
    later(&w, 0, 1);
    assert_eq!(counts(&check(&w).await), (1, 0));
    assert_eq!(market(&w, OFFICIAL).await.serial, Some(2));

    later(&w, 24, 0);
    reachable(&fx, false);
    assert_eq!(counts(&check(&w).await), (1, 1));
    assert_eq!(problem(&w, OFFICIAL).await.as_deref(), Some("fetch_failed"));
    later(&w, 0, 59);
    assert_eq!(counts(&check(&w).await), (0, 0));
    later(&w, 0, 1);
    reachable(&fx, true);
    assert_eq!(counts(&check(&w).await), (1, 0));
    assert_eq!(problem(&w, OFFICIAL).await, None);
    later(&w, 23, 59);
    assert_eq!(counts(&check(&w).await), (0, 0));
}

/// One that cannot be read does not keep the others from being read.
#[tokio::test]
async fn each_marketplace_has_its_own_result() {
    let (w, ours) = started().await;
    let (theirs, third) = (Fixture::new(), Fixture::new());
    ours.publish(&signed_with(&ours.key), vec![]);
    check(&w).await;
    let second = add(&w, &theirs, "a-market").await;
    let opts = add(&w, &third, "b-market").await;
    let before = [market(&w, OFFICIAL).await, market(&w, "a-market").await];

    reachable(&ours, false);
    let wrong = IndexOpts {
        sign_with: Some(theirs.other_key.clone()),
        ..second
    };
    theirs.publish(&wrong, vec![]);
    third.publish(&opts, vec![]);
    later(&w, 24, 0);
    assert_eq!(counts(&check(&w).await), (3, 2));
    assert_eq!(market(&w, "b-market").await.serial, Some(2));
    for (before, code) in before
        .into_iter()
        .zip(["fetch_failed", "index_signature_invalid"])
    {
        let after = market(&w, &before.id).await;
        let last = after.last_check.clone().unwrap();
        assert_eq!(last.at, w.now());
        assert_eq!(last.problem.unwrap().code, code);
        // The list stays, and with it from when it is.
        let last_check = before.last_check.clone();
        assert_eq!(
            MarketplaceView {
                last_check,
                ..after
            },
            before
        );
        // Why is for administrators.
        let member = w.plugins.marketplace_get(&w.member(), &before.id).await;
        assert!(member.unwrap().last_check.unwrap().problem.is_none());
    }
}

/// The check never accepts keys. An administrator does, as before.
#[tokio::test]
async fn new_keys_wait_for_an_administrator() {
    let (w, _ours) = started().await;
    let fx = Fixture::new();
    let opts = add(&w, &fx, ADDED).await;
    let before = market(&w, ADDED).await;
    let more = IndexOpts {
        listed_keys: vec![fx.key.public.clone(), fx.other_key.public.clone()],
        ..opts
    };
    fx.publish(&more, vec![]);
    later(&w, 24, 0);
    check(&w).await;
    assert_eq!(
        problem(&w, ADDED).await.as_deref(),
        Some("marketplace_keys_changed")
    );
    let after = market(&w, ADDED).await;
    assert_eq!((after.keys, after.trust), (before.keys, before.trust));
    assert_eq!(after.serial, before.serial);

    let approve = |keys: [&Signer; 2]| RefreshMarketplace {
        approved_fingerprints: keys.map(|k| k.fingerprint.clone()).to_vec(),
    };
    let approved = approve([&fx.key, &fx.other_key]);
    let m = w
        .plugins
        .marketplace_refresh(&w.admin(), ADDED, approved)
        .await
        .unwrap();
    assert_eq!((m.keys.len(), m.last_check.unwrap().problem), (2, None));
}

/// What a refusal says about numbers is there for the page, after Refresh and after the check alike.
#[tokio::test]
async fn an_older_list_is_shown_with_both_numbers() {
    let (w, fx) = started().await;
    let opts = signed_with(&fx.key);
    let old = fx.publish(&opts.serial(11), vec![]);
    fx.publish(&opts.serial(12), vec![]);
    check(&w).await;
    fx.show(&old);
    later(&w, 24, 0);
    let by_hand = w
        .plugins
        .marketplace_refresh(&w.admin(), OFFICIAL, RefreshMarketplace::default())
        .await;
    assert!(by_hand.is_err());
    let shown = market(&w, OFFICIAL).await.last_check.unwrap();
    later(&w, 1, 0);
    check(&w).await;
    let again = market(&w, OFFICIAL).await.last_check.unwrap();
    assert_eq!(shown.problem, again.problem);
    let problem = shown.problem.unwrap();
    assert_eq!(problem.code, "index_older");
    assert_eq!(problem.details, Some(json!({"found": 11, "known": 12})));
}

#[tokio::test]
async fn it_can_be_switched_off_and_refresh_still_works() {
    let (w, fx) = started().await;
    w.policy.check_updates.store(false, Ordering::SeqCst);
    fx.publish(&signed_with(&fx.key), vec![]);
    assert_eq!(counts(&check(&w).await), (0, 0));
    assert!(market(&w, OFFICIAL).await.last_check.is_none());
    w.plugins
        .marketplace_refresh(&w.admin(), OFFICIAL, RefreshMarketplace::default())
        .await
        .unwrap();
    assert!(market(&w, OFFICIAL).await.last_check.is_some());
}

/// A build without keys has nothing to read, and what is linked into a build comes from nowhere.
#[tokio::test]
async fn only_what_can_be_read_is_read() {
    let w = World::new().await;
    assert_eq!(counts(&check(&w).await), (0, 0));
}

/// The first versions of Wrapt have no keys. Who updates from one of them to a version with keys
/// gets the plugins of Wrapt without doing anything: no refresh, no approval of a key.
#[tokio::test]
async fn after_the_update_to_a_version_with_keys_our_plugins_are_there_by_themselves() {
    let mut w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w.start_with(without_keys()).await;
    let (ours, theirs) = (Fixture::new(), Fixture::new());
    publish(&ours, &ours.key);
    add(&w, &theirs, ADDED).await;
    later(&w, 24, 0);
    assert_eq!(counts(&check(&w).await), (1, 0), "only the added one");
    let before = market(&w, ADDED).await;
    assert_eq!(
        market(&w, OFFICIAL).await.unavailable,
        Some(MarketplaceUnavailable::NoKeys)
    );

    w.start_with(build_with(&ours, &[&ours.key, &ours.other_key]))
        .await;
    let official = market(&w, OFFICIAL).await;
    assert_eq!(official.unavailable, None);
    assert!(official.last_check.is_none(), "the start contacts nobody");
    later(&w, 1, 0);
    assert_eq!(counts(&check(&w).await), (1, 0), "the next hour reads it");
    assert_eq!(offered(&w).await, ["acme-theme"]);
    assert_eq!(install(&w, "acme-theme", None).await.unwrap(), "1.0.0");
    assert_eq!(market(&w, ADDED).await, before);
}

#[tokio::test]
async fn only_the_server_itself_runs_it() {
    let (w, _fx) = started().await;
    for cx in [w.admin(), w.member(), w.agent()] {
        let e = w.plugins.check_updates(&cx).await.unwrap_err();
        assert_eq!(e, PluginsError::Forbidden);
    }
}

/// Every hour a check that fails in the same way would fill the log with the same line.
#[tokio::test]
async fn the_audit_log_has_what_is_new() {
    let (w, fx) = started().await;
    let opts = signed_with(&fx.key);
    fx.publish(&opts, vec![]);
    check(&w).await;
    assert_eq!(w.audit_actions().await, ["plugins.marketplace_refresh"]);
    later(&w, 24, 0);
    check(&w).await;
    assert_eq!(w.audit_actions().await.len(), 1, "nothing changed");
    later(&w, 24, 0);
    reachable(&fx, false);
    for _ in 0..3 {
        check(&w).await;
        later(&w, 1, 0);
    }
    let refused = json!({"action": "marketplace_refresh", "code": "fetch_failed"});
    assert_eq!(w.audit_details("plugins.refused").await, refused);
    assert_eq!(w.audit_actions().await.len(), 2);
    reachable(&fx, true);
    fx.publish(&opts.top("colour", json!("green")), vec![]);
    check(&w).await;
    assert_eq!(w.audit_actions().await.len(), 3);
}

// ------------------------------------------------------------ at the plugin

/// Installed from the official marketplace at `version` (rows, as the installer leaves them).
async fn has(w: &World, id: &str, version: &str) {
    sqlx::query(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ($1, $2, 'content', 'skin', $3)",
    )
    .bind(id)
    .bind(OFFICIAL)
    .bind(version)
    .execute(w.test.admin())
    .await
    .unwrap();
}

async fn news(w: &World, id: &str) -> (Option<String>, bool) {
    let PluginView {
        update, withdrawn, ..
    } = w.plugins.get(&w.member(), id).await.unwrap();
    (update, withdrawn)
}

#[tokio::test]
async fn an_installed_plugin_says_what_its_marketplace_has() {
    let (mut w, fx) = started().await;
    let repository = new_repository();
    let release = |r: Release| fx.release(r.repo(&repository));
    let theme = |v: &str| Release::content("acme-theme", v);
    let (first, second) = (release(theme("1.0.0")), release(theme("1.1.0")));
    let not_for_us = [
        release(theme("1.2.0").compat(">=9.0")),
        release(theme("1.3.0").yanked()),
        release(theme("1.4.0-rc.1")),
    ];
    let opts = signed_with(&fx.key);
    let publish = |versions: Vec<&support::market::Released>, withdrawn: bool| {
        let mut entry: Value = fx.entry(&versions);
        if withdrawn {
            entry["versions"][0]["yanked"] = json!(true);
        }
        fx.publish(&opts, vec![entry]);
    };
    has(&w, "acme-theme", "1.0.0").await;
    has(&w, "acme-gone", "1.0.0").await;
    assert_eq!(news(&w, "acme-theme").await, (None, false), "never read");

    let mut all = vec![&first];
    all.extend(&not_for_us);
    publish(all.clone(), false);
    check(&w).await;
    assert_eq!(news(&w, "acme-theme").await, (None, false));
    assert_eq!(news(&w, "acme-gone").await, (None, false));

    all.push(&second);
    publish(all.clone(), false);
    later(&w, 24, 0);
    check(&w).await;
    assert_eq!(news(&w, "acme-theme").await, (Some("1.1.0".into()), false));
    // The answer of a change says the same as the list, and nothing was installed.
    let changed = w.plugins.disable(&w.admin(), "acme-theme").await.unwrap();
    assert_eq!(changed.update.as_deref(), Some("1.1.0"));
    assert_eq!(changed.version, "1.0.0");

    publish(all, true);
    later(&w, 24, 0);
    check(&w).await;
    assert_eq!(news(&w, "acme-theme").await, (Some("1.1.0".into()), true));
    publish(vec![&first], true);
    later(&w, 24, 0);
    check(&w).await;
    assert_eq!(news(&w, "acme-theme").await, (None, true));

    // A list that this build would not accept says nothing here either.
    let other = Fixture::new();
    let next = OfficialMarketplace {
        url: fx.market_url(),
        ..build_with(&other, &[&other.key, &other.other_key])
    };
    w.start_with(next).await;
    assert_eq!(news(&w, "acme-theme").await, (None, false));
}
