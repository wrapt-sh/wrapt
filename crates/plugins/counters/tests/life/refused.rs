//! What is refused before anything of a package is unpacked, and what a program that is not what
//! was approved leaves behind: nothing.

use serde_json::{Value, json};

use crate::between::{Between, Fate};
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

#[tokio::test(flavor = "multi_thread")]
async fn a_migration_that_no_package_may_have_is_refused_before_the_approval() {
    let mut world = World::new().await;
    for (number, sql, word) in [
        (
            "1.0.0",
            "COMMIT; DROP TABLE counters.change;",
            "BEGIN and COMMIT",
        ),
        (
            "1.0.1",
            "DELETE FROM identity.person;",
            "outside the schema",
        ),
    ] {
        world
            .publish(&[Version {
                number,
                smuggled: Some(sql),
                ..Version::default()
            }])
            .await;
        let (status, problem) = world.plan(number).await;
        assert_eq!(status, 409, "{problem}");
        assert_eq!(problem["module_code"], "package_invalid", "{problem}");
        assert!(problem.to_string().contains(word), "{problem}");
        nothing_is_there(&world).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_first_version_that_cannot_begin_its_work_leaves_nothing_behind() {
    const RESUME: &str = "/_wrapt/v0/resume";
    let between = Between::new();
    let mut world = World::new().await;
    world
        .publish(&[Version {
            script: Some(&between.script()),
            ..Version::default()
        }])
        .await;
    between.next(1000, RESUME, Fate::Dropped);
    let (status, problem) = world.install("1.0.0").await;
    assert!((400..600).contains(&status), "{status} {problem}");
    assert_eq!(problem["module_code"], "program_failed", "{problem}");
    // The registry remembers the version that was approved, as after a purge.
    assert_eq!(world.plugin().await["state"], "purged");
    sqlx::raw_sql(
        "DELETE FROM plugins.approval WHERE plugin_id = 'counters'; \
         DELETE FROM plugins.plugin_version WHERE plugin_id = 'counters'; \
         DELETE FROM plugins.plugin WHERE id = 'counters'",
    )
    .execute(world.test.admin())
    .await
    .unwrap();
    nothing_is_there(&world).await;

    between.next(0, RESUME, Fate::Dropped);
    let (status, installed) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{installed}");
    world.running().await;
}

/// Two plugins that want the same path, at the same moment: the first one is not over yet.
#[tokio::test(flavor = "multi_thread")]
async fn a_path_belongs_to_the_first_who_asks_for_it() {
    let mut world = World::new().await;
    world.publish_beside(
        "tally",
        &["TLY"],
        &Version {
            script: Some("exec sleep 600"),
            manifest: |m| {
                m["plugin"]["id"] = json!("tally");
                m["database"]["key_prefixes"] = json!(["TLY"]);
                m["permissions"] = json!({"scopes": ["tally:read"]});
                m["uses"] = json!({});
            },
            ..Version::default()
        },
    );
    world.publish(&[Version::default()]).await;
    let first = world.install_of("tally", "1.0.0");
    let second = async {
        world
            .until("the first one is under way", async || {
                world
                    .is("SELECT EXISTS (SELECT 1 FROM plugins.program WHERE plugin_id = 'tally')")
                    .await
                    .then_some(())
            })
            .await;
        world.install("1.0.0").await
    };
    let (status, refused) = tokio::select! {
        first = first => panic!("{first:?}"),
        second = second => second,
    };
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "path_taken", "{refused}");
}
