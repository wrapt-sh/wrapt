//! What is refused before anything of a package is unpacked, and what a program that is not what
//! was approved leaves behind: nothing.

use serde_json::{Value, json};

use crate::market::IndexOpts;
use crate::world::{ID, MARKET, Version, World};

/// Nothing of the plugin is on the disk or in the database.
async fn nothing_is_there(world: &World) {
    let folder = world.store.path().join("programs");
    if let Ok(entries) = std::fs::read_dir(&folder) {
        let left: Vec<_> = entries.map(|e| e.unwrap().file_name()).collect();
        assert!(left.is_empty(), "{left:?}");
    }
    for (what, sql) in [
        (
            "the schema",
            "SELECT count(*) FROM pg_namespace WHERE nspname = 'counters'",
        ),
        (
            "the login",
            "SELECT count(*) FROM pg_roles WHERE rolname = 'wrapt_p_' || \
             left(encode(sha256(convert_to(current_database() || ':counters', 'UTF8')), 'hex'), 8) \
             || '_counters'",
        ),
        (
            "the plugin",
            "SELECT count(*) FROM plugins.plugin WHERE id = 'counters'",
        ),
        (
            "a change",
            "SELECT count(*) FROM plugins.program WHERE plugin_id = 'counters'",
        ),
    ] {
        let n: i64 = world.one(sql).await;
        assert_eq!(n, 0, "{what} is there");
    }
}

/// Changes an entry of the index; the second value is another platform than this computer's.
type Change = fn(&mut Value, &str);

#[tokio::test(flavor = "multi_thread")]
async fn a_package_that_is_not_the_one_in_the_index_is_never_unpacked() {
    let mut world = World::new().await;
    let good = world.pack(&Version::default());
    let other_platform = if cfg!(target_os = "macos") {
        "x86_64-unknown-linux-gnu"
    } else {
        "x86_64-apple-darwin"
    };
    // Each case: what is wrong, how the entry says it, a word of the refusal.
    let cases: [(&str, Change, &str); 5] = [
        (
            "another hash",
            |e, _| e["archives"][0]["sha256"] = json!("0".repeat(64)),
            "hash",
        ),
        (
            "another platform",
            |e, other| e["archives"][0]["platform"] = json!(other),
            "platform",
        ),
        (
            "a newer Wrapt",
            |e, _| e["compat"]["wrapt"] = json!(">=99"),
            "compat",
        ),
        (
            "another version inside",
            |e, _| e["version"] = json!("1.0.1"),
            "manifest",
        ),
        (
            "a withdrawn version",
            |e, _| e["yanked"] = json!(true),
            "yanked",
        ),
    ];
    for (what, change, word) in cases {
        let mut entry = good.clone();
        change(&mut entry, other_platform);
        let version = entry["version"].as_str().unwrap().to_owned();
        world.publish_entries(vec![entry]).await;
        let (status, problem) = world.plan(&version).await;
        assert!((400..500).contains(&status), "{what}: {status} {problem}");
        assert!(
            problem.to_string().to_lowercase().contains(word),
            "{what}: {problem}"
        );
        nothing_is_there(&world).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_index_with_a_wrong_signature_changes_nothing() {
    let mut world = World::new().await;
    world.publish(&[Version::default()]).await;
    let changed = IndexOpts {
        tamper_after_signing: true,
        ..IndexOpts::signed(MARKET, &world.market.key)
    };
    for options in [changed, IndexOpts::signed(MARKET, &world.market.other_key)] {
        world.publish_index(&options);
        let (status, problem) = world
            .call(
                reqwest::Method::POST,
                &format!("/marketplaces/{MARKET}:refresh"),
                json!({}),
            )
            .await;
        assert!((400..500).contains(&status), "{status} {problem}");
    }
    nothing_is_there(&world).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_that_does_more_than_was_approved_leaves_nothing_behind() {
    let mut world = World::new().await;
    world
        .publish(&[Version {
            // The program has the job, the manifest does not name it.
            manifest: |m| m["permissions"]["jobs"] = json!(["counters.add"]),
            ..Version::default()
        }])
        .await;
    let (status, problem) = world.install("1.0.0").await;
    assert!((400..600).contains(&status), "{status} {problem}");
    assert!(
        problem
            .to_string()
            .contains("the job counters.tidy is not approved"),
        "{problem}"
    );
    nothing_is_there(&world).await;

    // The same place is free for a version that works.
    let good = world.pack(&Version {
        number: "1.0.2",
        ..Version::default()
    });
    world.publish_entries(vec![good]).await;
    let (status, installed) = world.install("1.0.2").await;
    assert_eq!(status, 200, "{installed}");
    assert_eq!(world.plugin().await["id"], ID);
}
