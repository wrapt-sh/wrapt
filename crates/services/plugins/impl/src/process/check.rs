//! Whether a program offers what an administrator approved, and nothing else.

use std::collections::BTreeSet;

use wrapt_plugin_link::wire::{Describe, PROTOCOL};
use wrapt_plugin_sdk::manifest::{Manifest, RESERVED_IDS};
use wrapt_settings::{DescribedSetting, SettingKind, SettingSpec, SettingsRegistry};

/// Every difference between the approved manifest and the program's answer, in plain words.
/// `addresses` are the first parts of the paths of the plugin's pages.
pub(crate) fn differences(manifest: &Manifest, d: &Describe, addresses: &[String]) -> Vec<String> {
    let mut found = Vec::new();
    let mut check = |ok: bool, text: String| {
        if !ok {
            found.push(text);
        }
    };
    let id = &manifest.plugin.id;
    let version = manifest.plugin.version.to_string();
    let own = format!("{}.", manifest.namespace());
    let permissions = &manifest.permissions;
    check(d.plugin == *id, format!("it says it is {:?}", d.plugin));
    check(
        d.version == version,
        format!("it says it is version {:?}", d.version),
    );
    check(
        d.protocol == PROTOCOL,
        format!("it speaks version {} of the plugin contract", d.protocol),
    );

    let paths = manifest
        .process
        .as_ref()
        .map(|p| p.paths.as_slice())
        .unwrap_or_default();
    for route in &d.routes {
        check(
            paths.iter().any(|p| owns(p, &route.path)),
            format!("the path {} is not in process.paths", route.path),
        );
    }
    let approved = manifest.process.as_ref().map(|p| p.websockets.as_slice());
    for path in &d.websockets {
        check(
            approved.unwrap_or_default().contains(path),
            format!("the path {path} is not in process.websockets"),
        );
    }
    let mut set = |what: &str, approved: &[String], offered: Vec<&String>| {
        let approved: BTreeSet<&String> = approved.iter().collect();
        for name in offered {
            check(
                approved.contains(name),
                format!("{what} {name} is not approved"),
            );
        }
    };
    let tools: Vec<String> = permissions
        .mcp_tools
        .iter()
        .map(|t| t.name.clone())
        .collect();
    set(
        "the tool",
        &tools,
        d.tools.iter().map(|t| &t.name).collect(),
    );
    set(
        "the job",
        &permissions.jobs,
        d.jobs.iter().map(|j| &j.kind).collect(),
    );
    set(
        "the event",
        &permissions.events_publish,
        d.events.iter().map(|e| &e.event_type).collect(),
    );
    let mut readable = permissions.events_consume.clone();
    readable.extend(permissions.events_publish.iter().cloned());
    set(
        "reading the event",
        &readable,
        d.consumers.iter().flat_map(|c| &c.types).collect(),
    );

    set(
        "the setting",
        &permissions.settings,
        d.settings.iter().map(|s| &s.key).collect(),
    );
    set(
        "reading the setting",
        &manifest.uses.settings,
        d.uses_settings.iter().collect(),
    );

    for (what, name) in d
        .consumers
        .iter()
        .map(|c| ("the consumer", &c.name))
        .chain(d.schedules.iter().map(|s| ("the schedule", &s.name)))
        .chain(d.tools.iter().map(|t| ("the tool", &t.name)))
        .chain(d.jobs.iter().map(|j| ("the job", &j.kind)))
        .chain(d.events.iter().map(|e| ("the event", &e.event_type)))
    {
        check(
            name.starts_with(&own),
            format!("{what} {name} does not start with {own}"),
        );
    }
    let prefixes: BTreeSet<&String> = manifest.key_prefixes().iter().collect();
    let described: BTreeSet<&String> = d.records.iter().map(|r| &r.prefix).collect();
    check(
        prefixes == described,
        "its key prefixes are not those in database.key_prefixes".to_owned(),
    );
    for record in &d.records {
        let mut parts = record.children.iter();
        check(
            page(addresses, &record.route, &["{key}"])
                && parts.all(|p| page(addresses, &p.route, &["{key}", "{number}"])),
            format!(
                "the page of the records {} is not a page of the plugin",
                record.prefix
            ),
        );
    }
    for prefix in &d.search {
        check(
            described.contains(prefix),
            format!("the search finds records {prefix}, which the plugin does not have"),
        );
    }
    for prefix in &d.comments {
        check(
            described.contains(prefix),
            format!("it has a rule for comments on records {prefix}, which it does not have"),
        );
    }
    let approved = manifest.database.as_ref().map(|d| d.link_kinds.as_slice());
    for link in &d.link_kinds {
        check(
            approved.unwrap_or_default().contains(&link.kind),
            format!(
                "the kind of link {} is not in database.link_kinds",
                link.kind
            ),
        );
    }
    let queues: BTreeSet<&String> = d.queues.iter().map(|q| &q.name).collect();
    for queue in &queues {
        check(
            **queue == manifest.namespace()
                || queue.starts_with(&format!("{}_", manifest.namespace())),
            format!("the queue {queue} does not start with the plugin's name"),
        );
    }
    if let Err(problem) = described_settings(manifest, d) {
        check(false, format!("its settings cannot be used: {problem}"));
    }
    for live in &d.live {
        check(
            described.contains(&live.prefix),
            format!(
                "the live collection {} holds records with the prefix {}, which the plugin does \
                 not have",
                live.name, live.prefix
            ),
        );
        // One name for the whole of Wrapt. The names of our own plugins are what they always were.
        let own = manifest.namespace().replace('_', "-");
        let name = live.name.replace('_', "-");
        let own = name.strip_prefix(&own);
        check(
            RESERVED_IDS.contains(&id.as_str())
                || own.is_some_and(|rest| rest.is_empty() || rest.starts_with('-')),
            format!(
                "the live collection {} does not start with the plugin's name",
                live.name
            ),
        );
    }
    let provided = d.contracts.iter().map(|c| (&c.name, c.version));
    check(
        provided.collect::<BTreeSet<_>>()
            == manifest
                .provides
                .contracts
                .iter()
                .map(|(name, version)| (name, *version))
                .collect(),
        "its contracts are not those in provides.contracts".to_owned(),
    );
    for problem in super::shell::problems(manifest, d) {
        check(false, problem);
    }
    let kinds: BTreeSet<&String> = d.jobs.iter().map(|j| &j.kind).collect();
    for queue in d
        .jobs
        .iter()
        .map(|j| &j.queue)
        .chain(d.schedules.iter().filter_map(|s| s.queue.as_ref()))
    {
        check(
            queues.contains(queue),
            format!("a job waits in the queue {queue}, which the plugin does not bring"),
        );
    }
    for schedule in &d.schedules {
        check(
            kinds.contains(&schedule.kind),
            format!(
                "the schedule {} starts the job {}, which the plugin does not have",
                schedule.name, schedule.kind
            ),
        );
    }
    found
}

/// The settings of the plugin as Wrapt keeps them.
///
/// # Errors
/// What is wrong with them, in plain words.
pub fn described_settings(manifest: &Manifest, d: &Describe) -> Result<Vec<SettingSpec>, String> {
    let module = manifest.namespace();
    let mut specs = Vec::new();
    for s in &d.settings {
        specs.push(SettingSpec::described(DescribedSetting {
            key: s.key.clone(),
            description: s.description.clone(),
            kind: if s.gate {
                SettingKind::Gate
            } else {
                SettingKind::Value
            },
            admin_only: s.admin_only,
            default: s.default.clone(),
            schema: s.schema.clone(),
        })?);
    }
    let named = specs.iter().map(|s| (module.clone(), s.clone())).collect();
    SettingsRegistry::build(named)
        .map(|_| specs)
        .map_err(|e| e.join("; "))
}

/// Whether `route` leads to a page of the plugin and has each of `fields` once. A reference to a
/// record is a link in the whole app: it must not lead to a page of somebody else or out of Wrapt.
fn page(addresses: &[String], route: &str, fields: &[&str]) -> bool {
    let Some((first, _)) = route.strip_prefix('/').and_then(|r| r.split_once('/')) else {
        return false;
    };
    let mut rest = route.to_owned();
    for field in fields {
        if rest.matches(field).count() != 1 {
            return false;
        }
        rest = rest.replace(field, "0");
    }
    addresses.iter().any(|a| a == first)
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'_'))
        && !rest.contains("//")
}

/// Whether `path` is `owned`, below it, or an action on all of it (`/api/v1/counters:reset`).
pub(crate) fn owns(owned: &str, path: &str) -> bool {
    path.strip_prefix(owned)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', ':']))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_has_what_is_below_it_and_its_actions() {
        let owned = "/api/v1/counters";
        for path in ["", "/CNT-1", "/CNT-1:add", ":reset"] {
            assert!(owns(owned, &format!("{owned}{path}")), "{path}");
        }
        for path in ["/api/v1/counters-of-others", "/api/v1/count", "/api/v1"] {
            assert!(!owns(owned, path), "{path}");
        }
    }

    #[test]
    fn a_record_leads_to_a_page_of_its_plugin() {
        let addresses = ["counters".to_owned(), "tally".to_owned()];
        for route in ["/counters/{key}", "/tally/of/{key}", "/tally/{key}/edit"] {
            assert!(page(&addresses, route, &["{key}"]), "{route}");
        }
        for route in [
            "",
            "/{key}",
            "/counters",
            "/counters/all",
            "/counters/{key}/{key}",
            "/admin/{key}",
            "//evil.example/{key}",
            "https://evil.example/{key}",
            "/counters//evil.example/{key}",
            "/counters/../admin/{key}",
            "/counters/%2e%2e/admin/{key}",
            "/counters/{key}?next=admin",
            "/counters/{key}#top",
            "/counters/{key}{id}",
            "/counters\\{key}",
            "javascript:/counters/{key}",
        ] {
            assert!(!page(&addresses, route, &["{key}"]), "{route}");
        }
        let part = "/counters/{key}/parts/{number}";
        assert!(page(&addresses, part, &["{key}", "{number}"]));
        assert!(!page(&addresses, "/counters/{key}", &["{key}", "{number}"]));
    }
}
