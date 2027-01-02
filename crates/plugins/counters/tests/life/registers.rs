//! What a plugin adds to the registers of the server: the pages of its records, its kinds of link
//! and its live lists. In every process, until the purge, and never what belongs to others.

use reqwest::Method;
use serde_json::{Value, json};
use wrapt_core::refs::Prefix;
use wrapt_graph::{LinkKindSpec, ModuleGraph, PrefixSpec};
use wrapt_realtime::CollectionSpec;

use crate::own;
use crate::watch::Watch;
use crate::world::{ID, OFFICIAL, Server, Version, Who, World};

/// What `server` says about `reference`.
async fn asked(server: &Server, reference: &str) -> Value {
    let path = format!("/refs/{reference}");
    let (status, body) = server
        .request(Who::Maya, Method::GET, &path, &Value::Null, "")
        .await
        .expect("an answer");
    assert_eq!(status, 200, "{body}");
    body
}

/// Waits until `server` says that the state of `reference` is `state`.
async fn becomes(world: &World, server: &Server, reference: &str, state: &str) -> Value {
    world
        .until(&format!("{reference} is {state}"), async || {
            let body = asked(server, reference).await;
            (body["state"] == state).then_some(body)
        })
        .await
}

#[tokio::test(flavor = "multi_thread")]
async fn every_server_knows_the_records_of_a_plugin_while_it_is_there() {
    let mut world = World::new().await;
    // Two servers of one instance, as during an update of Wrapt. This one installs nothing.
    let other = world.serve(false).await;
    world.publish(&[Version::default()]).await;
    let (status, body) = world.install("1.0.0").await;
    assert_eq!(status, 200, "{body}\n{}", world.log());
    let key = world.create("Cups of tea").await;

    let here = asked(world.server(), &key).await;
    assert_eq!(here["state"], "active", "{here}");
    assert_eq!(here["title"], "Cups of tea");
    assert_eq!(here["url"], format!("/counters/{key}"));
    let there = becomes(&world, &other, &key, "active").await;
    assert_eq!(there["url"], here["url"]);

    let topic = "collection:counters";
    let mut near = Watch::new(world.server(), Who::Maya, topic).await;
    let mut far = Watch::new(&other, Who::Maya, topic).await;
    world.add(&key, 2).await;
    for watch in [&mut near, &mut far] {
        let frame = watch.hears(&key).await;
        assert_eq!(frame["t"], "change", "{frame}");
    }

    // While the plugin is off or removed its records are not there, for nobody and without an
    // error. They come back with it.
    for (off, on) in [("disable", "enable"), ("remove", "enable")] {
        world.post(&format!("/plugins/{ID}:{off}"), json!({})).await;
        for server in [world.server(), &other] {
            let gone = becomes(&world, server, &key, "unavailable").await;
            assert_eq!((&gone["title"], &gone["url"]), (&Value::Null, &Value::Null));
        }
        world.post(&format!("/plugins/{ID}:{on}"), json!({})).await;
        for server in [world.server(), &other] {
            becomes(&world, server, &key, "active").await;
        }
    }

    world
        .post(&format!("/plugins/{ID}:remove"), json!({}))
        .await;
    world
        .post(&format!("/plugins/{ID}:purge"), json!({"confirm": ID}))
        .await;
    for server in [world.server(), &other] {
        becomes(&world, server, &key, "unavailable").await;
    }
    other.stop().await;
}

/// What the program below asks for besides its records.
const WANTS: &str = "WANTS";

/// Not a test: a program that has the name and the manifest of the example, and takes what is
/// not its own.
#[test]
#[ignore = "started by the tests below"]
fn a_greedy_program() {
    let wants = std::env::var(WANTS).expect("what the test asks for");
    let name: &'static str = if wants.starts_with("ours") {
        "tasks"
    } else {
        ID
    };
    let route = match wants.as_str() {
        "page" => "/admin/{key}",
        "way out" => "/counters/../../{key}",
        _ if name == ID => "/counters/{key}",
        _ => "/tasks/{key}",
    };
    let link = |kind| LinkKindSpec {
        kind,
        label: "comes before",
        inverse_label: "comes after",
        symmetric: false,
        allowed_from: None,
        allowed_to: None,
    };
    let kinds = match wants.as_str() {
        "link" => vec![link("counters_next")],
        "ours and more" => vec![link("precedes"), link("mentions")],
        "ours" => vec![link("precedes")],
        _ => Vec::new(),
    };
    let prefix = Prefix::new(if name == ID { "CNT" } else { "T" });
    let records = ModuleGraph {
        schema: wrapt_db::Schema::parse(name).unwrap(),
        module: name,
        prefixes: vec![PrefixSpec {
            prefix,
            module: name,
            entity_type: "counter",
            children: &[],
            autodetect: true,
            route,
            previous_owner: None,
        }]
        .leak(),
        namespaces: &[],
        link_kinds: kinds.leak(),
    };
    let list = if wants == "list" { "tasks" } else { name };
    let _ = wrapt_plugin_runtime::run(|plugin| {
        plugin
            .graph(records)
            .collection(CollectionSpec::new(list, prefix));
    });
}

fn greedy(wants: &str) -> String {
    format!(
        "{WANTS}='{wants}' exec '{}' --exact registers::a_greedy_program --ignored --nocapture",
        std::env::current_exe().unwrap().display(),
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_program_does_not_take_what_belongs_to_others() {
    let mut world = World::new().await;
    let not_a_page = "the page of the records CNT is not a page of the plugin";
    for (n, wants, word) in [
        (0, "page", not_a_page),
        (1, "way out", not_a_page),
        (2, "list", "the live collection tasks does not start with"),
        (
            3,
            "link",
            "the kind of link counters_next is not in database.link_kinds",
        ),
    ] {
        let number = format!("1.0.{n}");
        world
            .publish(&[Version {
                number: &number,
                script: Some(&greedy(wants)),
                ..Version::default()
            }])
            .await;
        let (status, problem) = world.install(&number).await;
        assert!((400..600).contains(&status), "{wants}: {status} {problem}");
        assert!(problem.to_string().contains(word), "{wants}: {problem}");
    }
    // What the administrator approved is fine.
    world
        .publish(&[Version {
            number: "1.1.0",
            script: Some(&greedy("link")),
            manifest: |m| m["database"]["link_kinds"] = json!(["counters_next"]),
            ..Version::default()
        }])
        .await;
    let (status, installed) = world.install("1.1.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
}

/// Our own plugins have kinds of link with a short name. That gives them nobody else's.
#[tokio::test(flavor = "multi_thread")]
async fn one_of_ours_has_short_kinds_of_link_and_takes_none_of_others() {
    let mut world = World::with_official().await;
    world.id = "tasks";
    world.prefixes = vec!["T"];
    let (more, fine) = (greedy("ours and more"), greedy("ours"));
    let version = |number, script, manifest| Version {
        number,
        oldest: "0.1.0",
        script: Some(script),
        manifest,
        ..Version::default()
    };
    world
        .publish(&[
            version("0.1.0", &more, |m| {
                own::manifest(m);
                m["database"]["link_kinds"] = json!(["precedes", "mentions"]);
            }),
            version("0.2.0", &fine, |m| {
                own::manifest(m);
                m["database"]["link_kinds"] = json!(["precedes"]);
            }),
        ])
        .await;
    if own::is_listed(&world).await {
        return; // This build contains the plugin.
    }
    own::has_room(&world).await;
    // From a marketplace that is not ours, the id itself is refused.
    let (status, refused) = world.plan("0.2.0").await;
    assert_eq!(status, 409, "{refused}");
    assert_eq!(refused["module_code"], "first_party_managed", "{refused}");

    world.publish_official(&[]).await;
    world.from = OFFICIAL;
    let (status, refused) = world.install("0.1.0").await;
    assert!((400..600).contains(&status), "{status} {refused}");
    let text = refused.to_string();
    assert!(text.contains("mentions"), "{text}");
    let kinds = "SELECT count(*) FROM graph.link_kind WHERE kind = 'precedes'";
    assert_eq!(world.one::<i64>(kinds).await, 0);

    let (status, installed) = world.install("0.2.0").await;
    assert_eq!(status, 200, "{installed}\n{}", world.log());
    assert_eq!(world.one::<i64>(kinds).await, 1);
}
