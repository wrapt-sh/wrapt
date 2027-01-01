//! A purge in which the plugin has work of its own that takes a while.
//!
//! The program of this test is the test binary itself, running [`a_plugin_that_cleans_up`].

use std::io::Write as _;
use std::path::Path;
use std::sync::Arc;

use reqwest::Method;
use serde_json::json;
use wrapt_plugin_runtime::Purged;

use crate::world::{ID, Version, World};

/// The file the plugin writes a line into for every part of its work. It is done when the file
/// `<file>.go` is there and it did three parts.
const PARTS: &str = "WRAPT_TEST_PARTS";

/// Not a test: the program of a plugin with nothing but something to clean up.
#[test]
#[ignore = "started by the test below"]
fn a_plugin_that_cleans_up() {
    let _ = wrapt_plugin_runtime::run(|plugin| {
        plugin.purge_with(|_| {
            Arc::new(|_| {
                Box::pin(async {
                    let path = std::env::var(PARTS).map_err(|e| e.to_string())?;
                    let mut file = std::fs::File::options()
                        .append(true)
                        .create(true)
                        .open(&path)
                        .map_err(|e| e.to_string())?;
                    writeln!(file, "part").map_err(|e| e.to_string())?;
                    let done = parts(Path::new(&path)) >= 3;
                    let go = Path::new(&format!("{path}.go")).exists();
                    Ok(if done && go {
                        Purged::Done
                    } else {
                        Purged::More
                    })
                })
            })
        });
    });
}

fn parts(file: &Path) -> usize {
    std::fs::read_to_string(file).map_or(0, |s| s.lines().count())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_plugins_part_goes_on_until_it_is_done_also_after_a_restart() {
    let mut world = World::new().await;
    let file = world.packages.path().join("parts");
    let script = format!(
        "{PARTS}='{}' exec '{}' --exact purge::a_plugin_that_cleans_up --ignored --nocapture",
        file.display(),
        std::env::current_exe().unwrap().display(),
    );
    world.prefixes.clear();
    world
        .publish(&[Version {
            script: Some(&script),
            // It offers nothing.
            manifest: |m| m["database"]["key_prefixes"] = json!([]),
            ..Version::default()
        }])
        .await;
    let (status, installed) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    world
        .post(&format!("/plugins/{ID}:remove"), json!({}))
        .await;

    // The request does not wait for ever, and says how far it is.
    let (status, purging) = world
        .call(
            Method::POST,
            &format!("/plugins/{ID}:purge"),
            json!({"confirm": ID}),
        )
        .await;
    assert_eq!(status, 200, "{purging}\n{}", world.log());
    assert_eq!(purging["program"]["state"], "purging", "{purging}");
    assert!(parts(&file) >= 3);
    // Nothing brings it back meanwhile.
    let (status, refused) = world
        .call(Method::POST, &format!("/plugins/{ID}:enable"), json!({}))
        .await;
    assert!((400..500).contains(&status), "{refused}");

    world.restart().await;
    let before = parts(&file);
    world
        .until("Wrapt goes on with it", async || {
            (parts(&file) > before).then_some(())
        })
        .await;
    std::fs::write(format!("{}.go", file.display()), "").unwrap();
    world
        .until("the end", async || {
            let plugin = world.plugin().await;
            (plugin["state"] == "purged").then_some(())
        })
        .await;
    assert!(
        world
            .is("SELECT NOT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = 'counters')")
            .await
    );
    // Who asked, and that it is over.
    let steps: Vec<String> = sqlx::query_scalar(
        "SELECT details->>'to' FROM audit.entry WHERE action = 'plugins.purge' ORDER BY id",
    )
    .fetch_all(world.test.admin())
    .await
    .unwrap();
    assert_eq!(steps, ["purging", "purged"]);
}
