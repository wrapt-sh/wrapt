//! The release build of the server contains no plugin of ours: without the feature
//! `bundled-plugins` no program links the implementation of a plugin whose manifest says
//! `core: false`. The plugins come from the manifests, so a new one is covered by itself.

#![allow(clippy::expect_used, clippy::unwrap_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde_json::Value;
use xtask::metadata::{self, DepKind, Member, Workspace};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("repository root")
        .to_path_buf()
}

fn json(path: &Path) -> Value {
    serde_json::from_str(&std::fs::read_to_string(path).expect("read")).expect("json")
}

/// The implementation crates of the plugins that are not core, by `plugins.lock`.
fn plugin_crates(workspace: &Workspace) -> BTreeSet<String> {
    let mut crates = BTreeSet::new();
    for plugin in json(&root().join("plugins.lock"))["plugins"]
        .as_array()
        .expect("plugins")
    {
        let path = plugin["path"].as_str().expect("path");
        let manifest = json(&root().join(path).join("wrapt-plugin.json"));
        if manifest["plugin"]["core"] == Value::Bool(true) {
            continue;
        }
        let dir = manifest["native"]["impl_crate"].as_str().expect("impl");
        let member = workspace
            .member_by_manifest(&format!("{dir}/Cargo.toml"))
            .unwrap_or_else(|| panic!("no crate in {dir}"));
        crates.insert(member.name.clone());
    }
    crates
}

/// The workspace crates `program` links, as Cargo resolves the features of the workspace.
fn linked(workspace: &Workspace, program: &str, default_features: bool) -> BTreeSet<String> {
    let mut on: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let first = if default_features {
        vec!["default".to_owned()]
    } else {
        Vec::new()
    };
    let mut todo = vec![(program.to_owned(), first)];
    while let Some((name, wanted)) = todo.pop() {
        let Some(member) = workspace.member(&name) else {
            continue;
        };
        let new = !on.contains_key(&name);
        let have = on.entry(name.clone()).or_default();
        let before = have.len();
        have.extend(wanted);
        expand(member, have);
        if !new && have.len() == before {
            continue;
        }
        let have = have.clone();
        for dep in member.deps.iter().filter(|d| d.kind == DepKind::Normal) {
            let key = dep.rename.as_deref().unwrap_or(&dep.name);
            let enabled = !dep.optional
                || have.contains(&format!("dep:{key}"))
                || have.contains(key)
                || have.iter().any(|f| f.starts_with(&format!("{key}/")));
            if !enabled {
                continue;
            }
            let mut features = dep.features.clone();
            if dep.uses_default_features {
                features.push("default".to_owned());
            }
            features.extend(have.iter().filter_map(|f| {
                let (of, feature) = f.split_once('/')?;
                (of.trim_end_matches('?') == key).then(|| feature.to_owned())
            }));
            todo.push((dep.name.clone(), features));
        }
    }
    on.into_keys().collect()
}

/// Adds what the features in `have` turn on inside `member`.
fn expand(member: &Member, have: &mut BTreeSet<String>) {
    let mut todo: Vec<String> = have.iter().cloned().collect();
    while let Some(feature) = todo.pop() {
        for next in member.features.get(&feature).into_iter().flatten() {
            if have.insert(next.clone()) {
                todo.push(next.clone());
            }
        }
    }
}

#[test]
fn a_program_without_the_bundled_plugins_links_no_plugin() {
    let workspace = metadata::load(Some(&root().join("Cargo.toml"))).expect("metadata");
    let plugins = plugin_crates(&workspace);
    assert!(plugins.len() >= 10, "{plugins:?}");
    // Every program that is made of the app, whatever its name.
    let programs: Vec<&Member> = workspace
        .members
        .iter()
        .filter(|m| {
            m.deps
                .iter()
                .any(|d| d.name == "wrapt-app" && d.kind == DepKind::Normal)
        })
        .collect();
    assert!(programs.len() >= 2, "{programs:?}");
    for program in programs {
        let all = linked(&workspace, &program.name, true);
        assert!(plugins.is_subset(&all), "{}: {all:?}", program.name);
        let core = linked(&workspace, &program.name, false);
        assert!(core.contains("wrapt-app") && core.contains("wrapt-threads"));
        let found: Vec<_> = core.intersection(&plugins).collect();
        assert!(found.is_empty(), "{} links {found:?}", program.name);
    }
}
