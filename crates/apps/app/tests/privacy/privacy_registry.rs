//! The privacy registry covers every table (SV7 G8, plan D4, ADR-0019 section 1): the registry
//! built by the real composition lists each table of each migrated schema in exactly one entry,
//! either under a category or as `not_personal`; a listed store that does not exist, a sweeper
//! rule without a handler and an entry with neither a handler nor a reason all fail; the RoPA
//! mentions every module. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::{BTreeMap, BTreeSet};

use support::build::in_this_build;
use support::{MAYA, app_with, session_cx};
use wrapt_core::principal::Role;
use wrapt_privacy_api::{Enforcement, PrivacyRegistry, Retention};

/// Every base table of every non-system schema, `<schema>.<table>`. A partition counts as its
/// parent, so only relations that are not partitions are listed.
async fn tables(t: &support::TestApp) -> BTreeSet<String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT n.nspname::text, c.relname::text \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND NOT c.relispartition \
           AND n.nspname <> 'public' AND n.nspname NOT LIKE 'pg\\_%' \
           AND n.nspname <> 'information_schema' AND c.relname <> '_sqlx_migrations'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    rows.into_iter().map(|(s, t)| format!("{s}.{t}")).collect()
}

/// Every partition of every non-system schema, `<schema>.<table>`. An entry may name one next to
/// its parent (Threads lists `threads.event_default`); it is an alias, not a second table.
async fn partitions(t: &support::TestApp) -> BTreeSet<String> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT n.nspname::text, c.relname::text \
         FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE c.relkind IN ('r', 'p') AND c.relispartition AND n.nspname <> 'public' \
           AND n.nspname NOT LIKE 'pg\\_%' AND n.nspname <> 'information_schema'",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    rows.into_iter().map(|(s, t)| format!("{s}.{t}")).collect()
}

/// What is wrong with the registry's coverage of `tables`: an empty list when nothing is.
fn coverage_problems(
    registry: &PrivacyRegistry,
    tables: &BTreeSet<String>,
    partitions: &BTreeSet<String>,
) -> Vec<String> {
    let listed: BTreeMap<&str, Vec<&str>> = registry.stores();
    let schemas: BTreeSet<&str> = tables.iter().filter_map(|t| t.split('.').next()).collect();
    let mut problems = Vec::new();
    for table in tables {
        let (schema, name) = table.split_once('.').unwrap();
        match listed.get(table.as_str()).map_or(0, Vec::len) {
            1 => {}
            0 => problems.push(format!(
                "table `{name}` of schema `{schema}` is listed by no privacy entry"
            )),
            _ => problems.push(format!(
                "table `{table}` is listed by several entries: {:?}",
                listed[table.as_str()]
            )),
        }
    }
    // A store under a migrated schema must be a table (object-store prefixes have no schema).
    for (store, modules) in &listed {
        let Some((schema, _)) = store.split_once('.') else {
            continue;
        };
        if schemas.contains(schema) && !tables.contains(*store) && !partitions.contains(*store) {
            problems.push(format!(
                "entry {modules:?} lists `{store}`, which is not a table of schema `{schema}`"
            ));
        }
    }
    problems
}

#[tokio::test]
async fn every_table_of_every_schema_is_listed_by_exactly_one_entry() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.privacy.registry().unwrap();
    let tables = tables(&t).await;
    let partitions = partitions(&t).await;
    assert!(tables.len() > 100, "{} tables", tables.len());
    // Partitions are not tables of their own: the parent is.
    assert!(tables.contains("threads.event"), "{tables:?}");
    assert!(
        !tables.iter().any(|t| t.starts_with("threads.event_20")),
        "{tables:?}"
    );
    let problems = coverage_problems(&registry, &tables, &partitions);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    if cfg!(not(feature = "bundled-plugins")) {
        return;
    }
    // The A/B tests schema (DT10 A19b): all of its tables, and the ClickHouse exposure table.
    for table in [
        "experiment",
        "flag",
        "decision",
        "result_snapshot",
        "tool_request",
    ] {
        assert!(tables.contains(&format!("experiments.{table}")), "{table}");
    }
    let listed = registry.stores();
    assert_eq!(
        listed.get("clickhouse:experiments.exposures_first"),
        Some(&vec!["ab"])
    );
    let experiments = tables
        .iter()
        .filter(|t| t.starts_with("experiments."))
        .count();
    assert!(experiments >= 20, "{experiments}");
}

#[tokio::test]
async fn the_coverage_check_names_an_uncovered_table_a_double_listing_and_a_typo() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.privacy.registry().unwrap();
    let partitions = partitions(&t).await;
    let mut tables = tables(&t).await;
    // A table nobody lists.
    tables.insert("loops.brand_new_table".to_owned());
    let problems = coverage_problems(&registry, &tables, &partitions);
    assert_eq!(
        problems,
        ["table `brand_new_table` of schema `loops` is listed by no privacy entry"]
    );
    // A listed store that does not exist: drop a real table from the set.
    let mut tables = self::tables(&t).await;
    tables.remove("loops.loop");
    let problems = coverage_problems(&registry, &tables, &partitions);
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("`loops.loop`") && problems[0].contains("not a table"));
    // A table listed twice: a second entry for it.
    let double = PrivacyRegistry::builder()
        .entry(
            wrapt_privacy_api::PrivacyEntry::new("one")
                .not_personal(&["loops.loop"])
                .no_handler("test"),
        )
        .entry(
            wrapt_privacy_api::PrivacyEntry::new("two")
                .not_personal(&["loops.loop"])
                .no_handler("test"),
        )
        .build()
        .unwrap();
    let only: BTreeSet<String> = ["loops.loop".to_owned()].into();
    let problems = coverage_problems(&double, &only, &BTreeSet::new());
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("`loops.loop`") && problems[0].contains("one"));
    assert!(problems[0].contains("two"));
}

fn the_rules_of_contacts_meetings_and_campaigns(registry: &PrivacyRegistry) {
    // The Directory's merge snapshots hold personal fields: they expire 90 days after the merge,
    // in the sweeper (so legal holds apply), like the CRM's own records.
    let directory = registry
        .entries()
        .iter()
        .find(|e| e.module == "directory")
        .unwrap();
    let rule = directory
        .retention
        .iter()
        .find(|r| r.key == "directory.merge_record")
        .expect("the merge snapshot retention rule");
    assert_eq!(rule.enforcement, Enforcement::Sweeper);
    assert_eq!(rule.default, Retention::Days(90));
    // Meetings' six transcript and video rules are sweeper rules (CC3 D9); only the unmatched
    // recordings' metadata stays with the recordings sweep, which has no meeting to hold.
    let meetings = registry
        .entries()
        .iter()
        .find(|e| e.module == "meetings")
        .unwrap();
    assert!(meetings.handler.is_some());
    let enforcement = |key: &str| {
        meetings
            .retention
            .iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no rule `{key}`"))
            .enforcement
    };
    for key in [
        "meetings.transcripts",
        "meetings.private_transcripts",
        "meetings.candidate_transcripts",
        "meetings.recordings",
        "meetings.private_recordings",
        "meetings.candidate_recordings",
        "meetings.participant_after_purge",
        "meetings.calendar_event",
    ] {
        assert_eq!(enforcement(key), Enforcement::Sweeper, "{key}");
    }
    assert_eq!(
        enforcement("meetings.unmatched_recordings"),
        Enforcement::ModuleJob("meetings.recordings_sweep")
    );
    // Campaigns sweeps the unmapped self-reported answers it queues (CM3a decision 17).
    let campaigns = registry
        .entries()
        .iter()
        .find(|e| e.module == "campaigns")
        .unwrap();
    assert!(campaigns.handler.is_some());
    let rule = campaigns
        .retention
        .iter()
        .find(|r| r.key == "campaigns.self_report_unmapped")
        .expect("the unmapped-answer retention rule");
    assert_eq!(rule.enforcement, Enforcement::Sweeper);
}

#[tokio::test]
async fn sweeper_rules_and_entries_have_their_handlers_and_the_ropa_names_every_module() {
    let t = app_with(vec![]).await;
    let registry = t.app.platform.privacy.registry().unwrap();
    for entry in registry.entries() {
        assert!(
            entry.handler.is_some()
                || entry
                    .no_handler_reason
                    .is_some_and(|reason| !reason.trim().is_empty()),
            "entry `{}` has neither a handler nor a reason",
            entry.module
        );
        for rule in &entry.retention {
            if rule.enforcement == Enforcement::Sweeper {
                assert!(
                    entry.handler.is_some(),
                    "sweeper rule `{}` has no handler",
                    rule.key
                );
            }
        }
    }
    // The module every handler-bearing lane adds is there.
    for module in [
        "crm",
        "directory",
        "tasks",
        "notes",
        "loops",
        "threads",
        "mail",
        "meetings",
        "revenue",
        "ab",
        "boards",
        "campaigns",
        "outreach",
    ]
    .into_iter()
    .filter(|module| in_this_build(module))
    {
        assert!(
            registry.entries().iter().any(|e| e.module == module),
            "no entry for `{module}`"
        );
    }
    // The trash rules of Threads and the CRM's people, deals and companies run in the sweeper, 30
    // days by default (retention plan D3), so legal holds apply to them.
    for (module, key) in [
        ("threads", "threads.trash"),
        ("crm", "crm.person_trash"),
        ("crm", "crm.trash"),
    ]
    .into_iter()
    .filter(|(module, _)| in_this_build(module))
    {
        let entry = registry
            .entries()
            .iter()
            .find(|e| e.module == module)
            .unwrap();
        let rule = entry
            .retention
            .iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no rule `{key}`"));
        assert_eq!(rule.enforcement, Enforcement::Sweeper, "`{key}`");
        assert_eq!(rule.default, Retention::Days(30), "`{key}`");
    }
    if cfg!(feature = "bundled-plugins") {
        the_rules_of_contacts_meetings_and_campaigns(&registry);
    }
    // Finished loop runs, page versions, detached inbox occurrences, old A/B snapshots and payloads and superseded ad rows expire through their modules' sweepers.
    for (module, key) in [
        ("loops", "loops.run"),
        ("notes", "notes.version"),
        ("shell", "shell.inbox_occurrence"),
        ("ab", "ab.result_snapshot"),
        ("ab", "ab.payload"),
        ("campaigns", "campaigns.ad_spend_day"),
        ("campaigns", "campaigns.ad_reach_window"),
    ]
    .into_iter()
    .filter(|(module, _)| in_this_build(module))
    {
        let entry = registry
            .entries()
            .iter()
            .find(|e| e.module == module)
            .unwrap();
        let rule = entry
            .retention
            .iter()
            .find(|r| r.key == key)
            .unwrap_or_else(|| panic!("no rule `{key}`"));
        assert_eq!(rule.enforcement, Enforcement::Sweeper, "{key}");
    }
    // The RoPA (what `wrapt admin privacy ropa` renders) mentions every module.
    let admin = session_cx(&t, MAYA, Role::Admin, 60);
    let ropa = t.app.platform.privacy.ropa(&admin).await.unwrap();
    let text = serde_json::to_string(&ropa).unwrap();
    for entry in registry.entries() {
        assert!(
            ropa.modules.iter().any(|m| m.module == entry.module),
            "the RoPA lacks `{}`",
            entry.module
        );
        assert!(text.contains(&format!("\"{}\"", entry.module)));
    }
    assert_eq!(ropa.modules.len(), registry.entries().len());
}
