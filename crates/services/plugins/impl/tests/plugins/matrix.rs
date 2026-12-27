//! The authorization matrix of the plugins service (ADR-0009, ADR-0115; `authz_matrix.yaml`):
//! principal x action, run through the real service. Every actor has a row with every action, and
//! an unknown action or actor fails the test. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use serde::Deserialize;
use support::market::{Fixture, IndexOpts, Release};
use support::{IVY, MAYA, RecordingPurge, TOM, World};
use wrapt_core::Ctx;
use wrapt_core::principal::{
    Principal, PrincipalKind, Role, Scope, ScopeSet, register_plugin_module,
};
use wrapt_plugins_api::{
    AddMarketplace, DataAccess, DataAddress, InstallRequest, MarketplaceSource,
    MarketplacesService, PlanRequest, PluginData, PluginInstallService, PluginServiceTier,
    PluginState, PluginsError, PluginsService, PublishEventRequest, RefreshMarketplace,
    UpgradeRequest,
};
use wrapt_testkit::ctx_for;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Matrix {
    actions: Vec<String>,
    rows: Vec<Row>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Row {
    name: String,
    actor: String,
    expect: BTreeMap<String, String>,
}

fn outcome<T>(r: &Result<T, PluginsError>) -> &'static str {
    match r {
        Ok(_) => "allow",
        Err(PluginsError::Forbidden) => "forbidden",
        Err(other) => panic!("a refusal outside the matrix: {other:?}"),
    }
}

/// The new actions: `allow` means the gate passed, so a refusal on the merits (an id taken,
/// nothing installed, a plan to approve) counts as `allow` too.
fn gate_outcome<T>(r: &Result<T, PluginsError>) -> &'static str {
    match r {
        Err(PluginsError::Forbidden) => "forbidden",
        _ => "allow",
    }
}

fn actor_cx(w: &World, actor: &str) -> Ctx {
    register_plugin_module("plugins").unwrap();
    let now = wrapt_core::time::Clock::now(w.clock.as_ref());
    let scoped = |kind, scope: &str| {
        let scopes: ScopeSet = [scope.parse::<Scope>().unwrap()].into_iter().collect();
        Principal::new(MAYA, Role::Admin, kind).with_scopes(scopes)
    };
    let p = match actor {
        "admin" => Principal::new(MAYA, Role::Admin, PrincipalKind::Session).with_auth_time(now),
        "member" => Principal::new(TOM, Role::Member, PrincipalKind::Session).with_auth_time(now),
        "guest" => Principal::new(IVY, Role::Guest, PrincipalKind::Session).with_auth_time(now),
        "agent" => Principal::new(MAYA, Role::Admin, PrincipalKind::Agent),
        "token_read" => scoped(PrincipalKind::Pat, "plugins:read"),
        "token_admin" => scoped(PrincipalKind::Pat, "plugins:admin"),
        "token_other" => scoped(PrincipalKind::Pat, "tasks:admin"),
        // A service plugin's token: the member role, scopes of its own (never `plugins:*`).
        "plugin_own" | "plugin_other" => {
            let id = if actor == "plugin_own" {
                "meetings"
            } else {
                "acme-sync"
            };
            let scopes: ScopeSet = ["notes:read".parse::<Scope>().unwrap()]
                .into_iter()
                .collect();
            Principal::new(TOM, Role::Member, PrincipalKind::ServiceAccount)
                .with_scopes(scopes)
                .with_plugin(id)
        }
        other => panic!("unknown actor {other}"),
    };
    ctx_for(p, w.clock.clone())
}

/// Puts `meetings` into the state the action starts from, so an allowed call succeeds.
async fn prepare(w: &World, action: &str) {
    let state = match action {
        "enable" => PluginState::Disabled,
        "purge" => PluginState::Maintenance,
        _ => PluginState::Enabled,
    };
    w.set_state("meetings", state).await;
}

#[tokio::test]
async fn the_service_matches_authz_matrix_yaml() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("authz_matrix.yaml");
    let matrix: Matrix = serde_norway::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();

    let w = World::new().await;
    w.policy
        .allow_local
        .store(true, std::sync::atomic::Ordering::SeqCst);
    w.purges.register(RecordingPurge::new("meetings"));
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    fx.publish(
        &IndexOpts::unsigned("example-market"),
        vec![fx.entry(&[&theme])],
    );
    let source = MarketplaceSource {
        url: fx.market_url(),
        ref_name: None,
        subdir: None,
    };
    let add = || AddMarketplace {
        url: fx.market_url(),
        ref_name: None,
        subdir: None,
        approved_fingerprints: Vec::new(),
        accept_unsigned: true,
    };
    w.plugins.marketplace_add(&w.admin(), add()).await.unwrap();
    let mut seen = Vec::new();
    for row in &matrix.rows {
        let mut actions: Vec<&String> = row.expect.keys().collect();
        actions.sort();
        let mut want: Vec<&String> = matrix.actions.iter().collect();
        want.sort();
        assert_eq!(actions, want, "row `{}` must cover every action", row.name);
        seen.push(row.actor.clone());
        let cx = actor_cx(&w, &row.actor);
        for action in &matrix.actions {
            prepare(&w, action).await;
            let got = match action.as_str() {
                "list" => outcome(&w.plugins.list(&cx).await),
                "get" => outcome(&w.plugins.get(&cx, "meetings").await),
                "enable" => outcome(&w.plugins.enable(&cx, "meetings").await),
                "disable" => outcome(&w.plugins.disable(&cx, "meetings").await),
                "remove" => outcome(&w.plugins.remove(&cx, "meetings").await),
                "purge" => outcome(&w.plugins.purge(&cx, "meetings", "meetings").await),
                "marketplace_list" => gate_outcome(&w.plugins.marketplace_list(&cx).await),
                "marketplace_preview" => {
                    gate_outcome(&w.plugins.marketplace_preview(&cx, source.clone()).await)
                }
                "marketplace_add" => gate_outcome(&w.plugins.marketplace_add(&cx, add()).await),
                "marketplace_refresh" => gate_outcome(
                    &w.plugins
                        .marketplace_refresh(&cx, "example-market", RefreshMarketplace::default())
                        .await,
                ),
                "marketplace_remove" => {
                    gate_outcome(&w.plugins.marketplace_remove(&cx, "example-market").await)
                }
                "plan" => gate_outcome(
                    &w.plugins
                        .plugin_plan(
                            &cx,
                            PlanRequest {
                                marketplace: "example-market".into(),
                                id: "acme-theme".into(),
                                version: None,
                            },
                        )
                        .await,
                ),
                "install" => gate_outcome(
                    &w.plugins
                        .plugin_install(
                            &cx,
                            InstallRequest {
                                marketplace: "example-market".into(),
                                id: "acme-theme".into(),
                                version: None,
                                approve: None,
                                projects: Vec::new(),
                            },
                        )
                        .await,
                ),
                "upgrade" => gate_outcome(
                    &w.plugins
                        .plugin_upgrade(&cx, "acme-theme", UpgradeRequest::default())
                        .await,
                ),
                "rotate_credentials" => {
                    gate_outcome(&w.plugins.rotate_credentials(&cx, "meetings").await)
                }
                "service_health" => gate_outcome(&w.plugins.service_health(&cx, "meetings").await),
                "refresh_tools" => gate_outcome(&w.plugins.refresh_tools(&cx, "meetings").await),
                "deliveries" => {
                    gate_outcome(&w.plugins.deliveries(&cx, "meetings", None, None, 10).await)
                }
                "retry_delivery" => gate_outcome(
                    &w.plugins
                        .retry_delivery(&cx, "meetings", uuid::Uuid::nil())
                        .await,
                ),
                "events_publish" => gate_outcome(
                    &w.plugins
                        .publish_event(
                            &cx,
                            "meetings",
                            PublishEventRequest {
                                event_type: "meetings.run.finished".into(),
                                subject: None,
                                project: None,
                                data: serde_json::json!({}),
                            },
                        )
                        .await,
                ),
                "data_service" | "data_viewer" => {
                    let access = if action == "data_service" {
                        DataAccess::Service
                    } else {
                        DataAccess::Viewer
                    };
                    let at = DataAddress {
                        access,
                        plugin: "meetings",
                        project: None,
                        collection: "state",
                    };
                    gate_outcome(&w.plugins.data_get(&cx, at, "k").await)
                }
                "content" => gate_outcome(&w.plugins.content(&cx, "acme-theme").await),
                other => panic!("unknown action {other}"),
            };
            assert_eq!(
                got, row.expect[action],
                "actor `{}` ({}) on `{action}`",
                row.name, row.actor
            );
        }
    }
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), matrix.rows.len(), "one row per actor");
}
