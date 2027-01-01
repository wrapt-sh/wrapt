//! What the plugin may add to people and companies: the database knows it from the manifest.

use reqwest::Method;
use serde_json::{Value, json};

use crate::world::{ID, Version, World};

/// The version uses the contacts when they are there.
fn uses(manifest: &mut Value) {
    manifest["dependencies"] = json!({"optional": {"directory": ">=0.1"}});
}

/// The version adds these fields to people, beside one identifier.
fn adds(manifest: &mut Value, fields: &[&str]) {
    uses(manifest);
    let fields = fields.iter().map(|name| {
        json!({"key": format!("counters.{name}"), "entity": "person", "label": name, "type": "text"})
    });
    manifest["provides"] = json!({"directory": {
        "identifier_kinds": [{
            "kind": "counters.badge", "entity": "person", "label": "Badge", "format": "<badge>",
        }],
        "attributes": fields.collect::<Vec<_>>(),
    }});
}

/// What the database lets the plugin add.
async fn added(world: &World) -> Option<String> {
    world
        .one("SELECT string_agg(name, ' ' ORDER BY name) FROM directory.declaration WHERE plugin_id = 'counters'")
        .await
}

/// Whether the plugin may call the function that keeps its fields, and the one that only the
/// plugin of the contacts themselves needs.
async fn may_call(world: &World) -> (bool, bool) {
    let may = async |function: &str| {
        world
            .is(&format!(
                "SELECT bool_or(has_function_privilege('harness_counters', p.oid, 'EXECUTE')) \
                 FROM pg_proc p WHERE p.pronamespace = 'directory_api_v1'::regnamespace \
                 AND p.proname = '{function}'"
            ))
            .await
    };
    (may("write_attributes").await, may("upsert_person").await)
}

#[tokio::test(flavor = "multi_thread")]
async fn what_it_adds_to_contacts_is_what_its_manifest_says() {
    let mut world = World::new().await;
    let here = "SELECT to_regnamespace('directory_api_v1') IS NOT NULL";
    let has_contacts = world.is(here).await;
    world
        .publish(&[
            Version {
                manifest: uses,
                ..Version::default()
            },
            Version {
                number: "1.1.0",
                ..Version::default()
            },
            Version {
                number: "1.2.0",
                manifest: |m| adds(m, &["mood"]),
                ..Version::default()
            },
            Version {
                number: "1.3.0",
                manifest: |m| adds(m, &["mood", "team"]),
                ..Version::default()
            },
        ])
        .await;
    let (status, plugin) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{plugin}");
    if !has_contacts {
        // This build has no contacts: the plugin works without them.
        return;
    }
    let mut seen = vec![(may_call(&world).await, added(&world).await)];
    for version in ["1.1.0", "1.2.0", "1.3.0"] {
        let (status, plugin) = world.update(version).await;
        assert_eq!(status, 200, "{plugin}");
        seen.push((may_call(&world).await, added(&world).await));
    }
    let expected = [
        ((true, false), None),
        ((false, false), None),
        ((true, false), Some("counters.badge counters.mood")),
        (
            (true, false),
            Some("counters.badge counters.mood counters.team"),
        ),
    ];
    assert_eq!(
        seen,
        expected.map(|(may, adds)| (may, adds.map(str::to_owned)))
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn after_a_purge_it_adds_nothing_to_contacts() {
    let mut world = World::new().await;
    let here = "SELECT to_regnamespace('directory_api_v1') IS NOT NULL";
    if !world.is(here).await {
        return;
    }
    world
        .publish(&[Version {
            manifest: |m| adds(m, &["mood"]),
            ..Version::default()
        }])
        .await;
    let (status, plugin) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{plugin}");
    let path = format!("/plugins/{ID}");
    world.post(&format!("{path}:remove"), json!({})).await;
    // Its data is still there, and so is the right to answer a request about a person.
    assert!(added(&world).await.is_some());
    let (status, purged) = world
        .call(
            Method::POST,
            &format!("{path}:purge"),
            json!({"confirm": ID}),
        )
        .await;
    assert_eq!(status, 200, "{purged}");
    assert_eq!(added(&world).await, None);
    // The role itself stays while another database has the plugin too.
    let rights = "SELECT EXISTS (SELECT 1 FROM pg_shdepend d JOIN pg_roles r ON r.oid = d.refobjid \
         WHERE r.rolname = 'harness_counters' \
         AND d.dbid = (SELECT oid FROM pg_database WHERE datname = current_database()))";
    assert!(!world.is(rights).await, "it has no rights here any more");
}
