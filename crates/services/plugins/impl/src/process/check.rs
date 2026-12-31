//! Whether a program offers what an administrator approved, and nothing else.

use std::collections::BTreeSet;

use wrapt_plugin_link::wire::{Describe, PROTOCOL};
use wrapt_plugin_sdk::manifest::Manifest;

/// Every difference between the approved manifest and the program's answer, in plain words.
pub(crate) fn differences(manifest: &Manifest, d: &Describe) -> Vec<String> {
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
    for link in &d.link_kinds {
        check(
            link.kind.starts_with(&format!("{}_", manifest.namespace())),
            format!(
                "the kind of link {} does not start with {}_",
                link.kind,
                manifest.namespace()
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

/// Whether `path` is `owned` or below it.
pub(crate) fn owns(owned: &str, path: &str) -> bool {
    path.strip_prefix(owned)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}
