//! An index that is newer than the Wrapt that reads it: what it does not know is left out, and the
//! rest stays usable. The strict reading, for whoever publishes an index, refuses all of it.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use semver::Version;
use serde_json::{Value, json};
use wrapt_plugin_sdk::marketplace::{LeftOut, Reading, parse, read, read_head};
use wrapt_plugin_sdk::refusal::Refusal;

fn version(number: &str) -> Value {
    json!({
        "version": number,
        "commit": "a".repeat(40),
        "sha256": "b".repeat(64),
        "compat": {"wrapt": ">=0.1.0", "plugin_api": "1"},
    })
}

fn package(platform: &str) -> Value {
    json!({
        "platform": platform,
        "url": "https://git.example/acme.zip",
        "sha256": "c".repeat(64),
    })
}

/// Two plugins: `acme-theme` with 1.0.0 and 1.1.0, and the program `acme-board` with 2.0.0.
fn index() -> Value {
    let mut program = version("2.0.0");
    program.as_object_mut().unwrap().remove("sha256");
    program["archives"] = json!([package("x86_64-unknown-linux-gnu")]);
    json!({
        "serial": 7,
        "marketplace": {"id": "example-market", "name": "Example", "owner": {"name": "Acme"}},
        "plugins": [
            {
                "id": "acme-theme",
                "repository": "https://git.example/theme",
                "kind": "skin",
                "tier": "content",
                "license": "Apache-2.0",
                "versions": [version("1.0.0"), version("1.1.0")],
            },
            {
                "id": "acme-board",
                "repository": "https://git.example/board",
                "kind": "module",
                "tier": "process",
                "license": "Apache-2.0",
                "versions": [program],
            },
        ],
    })
}

/// The ids with their versions, as `id 1.0.0 1.1.0`.
fn understood(r: &Reading) -> Vec<String> {
    let all = r.index.plugins.iter().map(|p| {
        let versions: Vec<String> = p.versions.iter().map(|v| v.version.to_string()).collect();
        format!("{} {}", p.id, versions.join(" ")).trim().to_owned()
    });
    all.collect()
}

fn pointer(r: Refusal) -> String {
    match r {
        Refusal::IndexInvalid { pointer, .. } => pointer,
        other => panic!("{other:?}"),
    }
}

fn is_refused_by_the_strict_reading(index: &Value) {
    let refused = parse(&index.to_string()).unwrap_err();
    assert_eq!(refused.code(), "index_invalid");
}

#[test]
fn a_known_index_is_read_as_a_whole() {
    let r = read(&index()).unwrap();
    assert_eq!(
        understood(&r),
        ["acme-theme 1.0.0 1.1.0", "acme-board 2.0.0"]
    );
    assert_eq!(r.left_out, []);
    assert_eq!(r.index, parse(&index().to_string()).unwrap());
    assert_eq!(r.index.serial, Some(7));
    assert_eq!(read_head(&index()).unwrap().serial, Some(7));
}

#[test]
fn unknown_fields_at_the_top_have_no_meaning() {
    for at in ["", "/marketplace", "/marketplace/owner"] {
        let mut i = index();
        i.pointer_mut(at).unwrap()["colour"] = json!("green");
        is_refused_by_the_strict_reading(&i);
        let r = read(&i).unwrap();
        assert_eq!(r.index, read(&index()).unwrap().index, "{at}");
        assert_eq!(r.left_out, [], "{at}");
    }
}

#[test]
fn a_version_with_something_unknown_is_left_out_alone() {
    type Change = fn(&mut Value);
    let changes: [(&str, Change); 6] = [
        ("a field", |v| v["needs_gpu"] = json!(true)),
        ("a field of compat", |v| v["compat"]["node"] = json!("24")),
        ("a range", |v| v["compat"]["wrapt"] = json!("newest")),
        ("the plugin API", |v| {
            v["compat"]["plugin_api"] = json!("2b");
        }),
        ("the hash", |v| v["sha256"] = json!("blake3:1234")),
        ("yanked", |v| v["yanked"] = json!("later")),
    ];
    for (what, change) in changes {
        let mut i = index();
        change(&mut i["plugins"][0]["versions"][1]);
        is_refused_by_the_strict_reading(&i);
        let r = read(&i).unwrap();
        assert_eq!(
            understood(&r),
            ["acme-theme 1.0.0", "acme-board 2.0.0"],
            "{what}"
        );
        let out = LeftOut {
            plugin: "acme-theme".into(),
            version: Some("1.1.0".into()),
        };
        assert_eq!(r.left_out, [out], "{what}");
    }
}

#[test]
fn an_unknown_field_of_a_package_leaves_the_version_out() {
    let mut i = index();
    i["plugins"][1]["versions"][0]["archives"][0]["libc"] = json!("musl");
    is_refused_by_the_strict_reading(&i);
    let r = read(&i).unwrap();
    assert_eq!(understood(&r), ["acme-theme 1.0.0 1.1.0", "acme-board"]);
    assert_eq!(r.left_out.len(), 1);
}

/// A package for other computers says nothing about this one.
#[test]
fn the_name_of_an_unknown_platform_hides_nothing() {
    let mut i = index();
    let packages = i["plugins"][1]["versions"][0]["archives"]
        .as_array_mut()
        .unwrap();
    packages.push(package("riscv64gc-unknown-freebsd"));
    is_refused_by_the_strict_reading(&i);
    let r = read(&i).unwrap();
    assert_eq!(understood(&r), understood(&read(&index()).unwrap()));
    assert_eq!(r.left_out, []);
    let v = &r.index.plugins[1].versions[0];
    assert!(v.archive(Some("x86_64-unknown-linux-gnu")).is_ok());
    let none = v.archive(Some("aarch64-apple-darwin")).unwrap_err();
    assert_eq!(none.code(), "platform_unsupported");
}

#[test]
fn a_plugin_with_something_unknown_is_left_out_as_a_whole() {
    type Change = fn(&mut Value);
    let changes: [(&str, Change); 5] = [
        ("a field", |p| p["bundle"] = json!(["acme-icons"])),
        ("a kind", |p| p["kind"] = json!("hologram")),
        ("a tier", |p| p["tier"] = json!("wasm")),
        ("no list of versions", |p| {
            p["versions"] = json!({"from": "elsewhere"});
        }),
        ("a prefix", |p| p["prefixes"] = json!(["Theme"])),
    ];
    for (what, change) in changes {
        let mut i = index();
        change(&mut i["plugins"][0]);
        is_refused_by_the_strict_reading(&i);
        let r = read(&i).unwrap();
        assert_eq!(understood(&r), ["acme-board 2.0.0"], "{what}");
        let out = LeftOut {
            plugin: "acme-theme".into(),
            version: None,
        };
        assert_eq!(r.left_out, [out], "{what}");
    }
}

/// These are mistakes or worse, and no Wrapt will ever read them differently.
#[test]
fn what_is_wrong_for_every_wrapt_refuses_the_whole_index() {
    type Change = fn(&mut Value);
    let changes: [(&str, Change, &str); 8] = [
        (
            "no id",
            |i| i["marketplace"]["id"] = json!(null),
            "/marketplace/id",
        ),
        (
            "an id that is none",
            |i| i["marketplace"]["id"] = json!("A B"),
            "/marketplace/id",
        ),
        ("no plugins", |i| i["plugins"] = json!("none"), "/plugins"),
        (
            "a plugin without an id",
            |i| i["plugins"][0]["id"] = json!(5),
            "/plugins/0/id",
        ),
        (
            "a plugin twice, one of them unknown",
            |i| {
                i["plugins"][1]["id"] = json!("acme-theme");
                i["plugins"][1]["kind"] = json!("hologram");
            },
            "/plugins/1/id",
        ),
        (
            "a version twice, one of them unknown",
            |i| {
                i["plugins"][0]["versions"][1]["version"] = json!("1.0.0");
                i["plugins"][0]["versions"][1]["needs_gpu"] = json!(true);
            },
            "/plugins/0/versions/1/version",
        ),
        (
            "a number that is none",
            |i| i["serial"] = json!("12"),
            "/serial",
        ),
        ("the number nought", |i| i["serial"] = json!(0), "/serial"),
    ];
    for (what, change, at) in changes {
        let mut i = index();
        change(&mut i);
        is_refused_by_the_strict_reading(&i);
        assert_eq!(pointer(read(&i).unwrap_err()), at, "{what}");
    }
    assert_eq!(pointer(read(&json!([1])).unwrap_err()), "");
}

#[test]
fn what_was_left_out_is_named_to_whoever_asks_for_it() {
    let mut i = index();
    i["plugins"][0]["versions"][1]["needs_gpu"] = json!(true);
    i["plugins"][1]["tier"] = json!("wasm");
    let r = read(&i).unwrap();
    let wrapt = Version::new(0, 1, 0);
    let theme = r.find("acme-theme").unwrap().unwrap();
    let choose = |wanted: Option<&str>| r.choose_version(theme, &wrapt, 1, wanted);
    assert_eq!(choose(None).unwrap().version, Version::new(1, 0, 0));
    assert_eq!(
        choose(Some("1.1.0")).unwrap_err().code(),
        "version_needs_newer_wrapt"
    );
    assert_eq!(
        choose(Some("3.0.0")).unwrap_err().code(),
        "version_not_found"
    );
    let board = r.find("acme-board").unwrap_err();
    assert_eq!(board.code(), "version_needs_newer_wrapt");
    assert_eq!(r.find("acme-none"), Ok(None));

    // When nothing else is there, that is the reason.
    i["plugins"][0]["versions"][0]["needs_gpu"] = json!(true);
    let r = read(&i).unwrap();
    let theme = r.find("acme-theme").unwrap().unwrap();
    let e = r.choose_version(theme, &wrapt, 1, None).unwrap_err();
    assert_eq!(e.code(), "version_needs_newer_wrapt");
}

#[test]
fn a_test_version_is_for_those_who_name_it() {
    let mut i = index();
    let all = ["1.0.0", "1.1.0-rc.1", "1.1.0-rc.2"].map(version);
    i["plugins"][0]["versions"] = json!(all);
    let chosen = |i: &Value, wanted: Option<&str>| {
        let r = read(i).unwrap();
        let theme = r.find("acme-theme").unwrap().unwrap();
        r.choose_version(theme, &Version::new(0, 1, 0), 1, wanted)
            .map(|v| v.version.to_string())
            .map_err(|e| e.code())
    };
    assert_eq!(chosen(&i, None), Ok("1.0.0".into()));
    assert_eq!(chosen(&i, Some("1.1.0-rc.1")), Ok("1.1.0-rc.1".into()));
    // Whoever runs rc.1 is offered 1.1.0 when it is there, and not rc.2.
    i["plugins"][0]["versions"][0]["version"] = json!("1.1.0");
    assert_eq!(chosen(&i, None), Ok("1.1.0".into()));
    i["plugins"][0]["versions"]
        .as_array_mut()
        .unwrap()
        .remove(0);
    assert_eq!(chosen(&i, None), Err("only_test_versions"));
}
