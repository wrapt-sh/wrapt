//! The callers of Mail through the composed app (PL7 Mail plan, task M2): the Threads grant
//! drops Mail's scopes and toolsets while Mail is not enabled, asked with the real plugin gate
//! under the module namespace `outreach` (the plugin id `mail` always passes); the
//! Projects rollout gate does not wait for a Mail that is not enabled. Gmail is the fake on
//! loopback. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_lines,
    dead_code
)]

use crate::client;
use crate::support;

use serde_json::Value;
use support::TestApp;
use wrapt_plugins_api::{ModuleProbe, PluginState};
use wrapt_threads_api::DataSource;

use client::{World, world};

const STATES: [PluginState; 3] = [
    PluginState::Disabled,
    PluginState::Maintenance,
    PluginState::Purged,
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

/// What a thread's grant carries when the installed modules are filtered through the gate the way
/// `ThreadsDeps::granted_modules` filters them (`module_probe.enabled(source.as_str())`).
fn granted(t: &TestApp) -> wrapt_threads::grants::GrantAccess {
    let gate = &t.app.platform.plugin_gate;
    let modules: Vec<DataSource> = DataSource::ALL
        .iter()
        .copied()
        .filter(|m| gate.enabled(m.as_str()))
        .collect();
    wrapt_threads::grants::access_for(&modules, &[])
}

fn has_mail(access: &wrapt_threads::grants::GrantAccess) -> (bool, bool) {
    (
        access.scopes.iter().any(|s| s.starts_with("outreach:")),
        access.toolsets.iter().any(|s| s.starts_with("outreach")),
    )
}

#[tokio::test]
async fn the_threads_grant_drops_mail_in_every_state_but_enabled_with_the_real_gate() {
    let w = world().await;
    let t = &w.api.t;
    assert_eq!(has_mail(&granted(t)), (true, true), "enabled");
    for state in STATES {
        force_state(t, "mail", state).await;
        assert_eq!(has_mail(&granted(t)), (false, false), "{state:?}");
        // The other modules stay granted.
        let access = granted(t);
        assert!(
            access.scopes.contains(&"crm:write".to_owned()),
            "{state:?}: {:?}",
            access.scopes
        );
        assert!(
            access.toolsets.contains(&"campaigns".to_owned()),
            "{state:?}"
        );
    }
    force_state(t, "mail", PluginState::Enabled).await;
    assert_eq!(has_mail(&granted(t)), (true, true), "enabled again");
}

#[tokio::test]
async fn the_plugin_id_is_not_the_namespace_the_probe_answers_for() {
    // The reason the grant and the Loops probe ask for `outreach`: `mail` is not a namespace.
    let w = world().await;
    let t = &w.api.t;
    force_state(t, "mail", PluginState::Disabled).await;
    let gate = &t.app.platform.plugin_gate;
    assert!(!gate.enabled(wrapt_outreach_api::MODULE), "outreach");
    assert!(gate.enabled("mail"), "`mail` always passes: do not ask it");
}

async fn rest(w: &World, verb: &str, uri: &str) -> (u16, Value) {
    let (status, _, body) = w.api.call(Some(&w.api.maya), verb, uri, None).await;
    (status, body)
}

#[tokio::test]
async fn a_mail_that_is_not_enabled_counts_as_ready_for_the_projects_rollout() {
    let w = world().await;
    let t = &w.api.t;
    // A draft, a send request and their entities that predate projects.
    let p = &t.app.platform;
    let cx = wrapt_core::Ctx::system("outreach.tests", p.clock.clone());
    wrapt_outreach::testkit::drafts::seed(
        &p.db,
        &p.graph,
        &cx,
        &wrapt_outreach::testkit::drafts::Seed {
            on_behalf_of: support::TOM.as_uuid(),
            to: &["ana@acme.example"],
            subject: "Hello from the example team",
            body: "Hi Ana, a short note.",
            readers: &[support::MAYA.as_uuid()],
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE graph.entity SET project_id = NULL WHERE module = 'outreach'")
        .execute(t.test.admin())
        .await
        .unwrap();
    for state in STATES {
        force_state(t, "mail", state).await;
        let (_, body) = rest(&w, "POST", "/api/v1/projects:activateIsolation").await;
        let body = body.to_string();
        assert!(
            !body.contains("outreach") && !body.contains("\"mail\""),
            "{state:?}: Mail is not asked: {body}"
        );
    }
}
