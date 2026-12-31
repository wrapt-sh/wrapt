//! The `<module>.retention_logs` jobs keep running while their plugin is disabled or in
//! maintenance (ADR-0115 A2, retention plan D1/D2): retention is a duty to the people the rows
//! are about, not a feature of the plugin. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::build::of_this_build;
use support::{TestApp, app_with};
use wrapt_plugins_api::PluginState;

/// Plugin id and its retention job.
const PLUGIN_KINDS: [(&str, &str); 9] = [
    ("analytics", "analytics.retention_logs"),
    ("web-analytics", "web.retention_logs"),
    ("revenue", "revenue.retention_logs"),
    ("campaigns", "campaigns.retention_logs"),
    ("crm", "crm.retention_logs"),
    ("threads", "threads.retention_logs"),
    ("notes", "notes.retention_logs"),
    ("shell", "shell.retention_logs"),
    ("ab-tests", "ab.retention_logs"),
];

/// Kinds of the platform services, which no plugin owns.
const SERVICE_KINDS: [&str; 6] = [
    "jobs.retention_logs",
    "events.retention_logs",
    "identity.retention_logs",
    "files.retention_logs",
    "privacy.retention_logs",
    "console.retention_logs",
];

async fn force_state(t: &TestApp, id: &str, state: PluginState) {
    sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
        .bind(id)
        .bind(state.as_str())
        .execute(t.test.admin())
        .await
        .unwrap();
    t.app
        .platform
        .plugin_gate
        .refresh(&t.app.platform.plugins)
        .await
        .unwrap();
}

#[tokio::test]
async fn retention_jobs_run_while_their_plugin_is_disabled_or_in_maintenance() {
    let t = app_with(vec![]).await;
    let gate = &t.app.platform.plugin_gate;
    for kind in SERVICE_KINDS {
        assert!(gate.job_runs(kind), "{kind} runs");
    }
    for state in [
        PluginState::Enabled,
        PluginState::Disabled,
        PluginState::Maintenance,
    ] {
        for (plugin, kind) in PLUGIN_KINDS {
            if of_this_build(&[kind]).is_empty() {
                continue;
            }
            force_state(&t, plugin, state).await;
            assert!(gate.job_runs(kind), "{state:?}: {kind} must run");
        }
    }
}
