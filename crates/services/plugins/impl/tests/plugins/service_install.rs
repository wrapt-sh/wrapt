//! The install branch of the service tier (PL8 T3, amendments A1, A6, A8): a service plugin is
//! installed from a git marketplace against a fake service on loopback, its token and signing
//! secret are minted for exactly the approved permissions and shown once, rotation, upgrades that
//! widen or narrow, an endpoint change under auto-approval, and the disable, enable, remove and
//! purge sequence. Identity and the vault are fakes here (the real token behaviour is tested in
//! `wrapt-identity` and `wrapt-app`). Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use support::World;
use support::fake_service::FakeService;
use support::market::{Fixture, IndexOpts, Release, Released};
use uuid::Uuid;
use wrapt_plugins_api::{
    AddMarketplace, InstallOutcome, InstallPlan, InstallRequest, MarketplacesService, PlanOutcome,
    PlanRequest, PluginInstallService, PluginState, PluginView, PluginsError, PluginsService,
    ServiceVault, UpgradeRequest,
};

const MARKET: &str = "example-market";
const ID: &str = "acme-sync";

fn code(e: &PluginsError) -> &'static str {
    e.module_code().unwrap_or("none")
}

async fn world() -> World {
    let w = World::with_service().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

fn perms(scopes: &[&str], classes: &[&str]) -> Value {
    json!({
        "scopes": scopes,
        "data_classes": classes,
        "events_publish": ["acme_sync.run.finished"],
        "events_consume": ["notes.page.updated"],
        "mcp_tools": ["acme_sync.run"],
        "data_collections": [{"name": "state", "data_class": "internal"}],
    })
}

fn release(version: &str, endpoint: &str, p: Value) -> Release {
    Release::service(ID, version, endpoint).permissions(p)
}

async fn market(w: &World, fx: &Fixture, versions: &[&Released]) {
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(versions)]);
    w.plugins
        .marketplace_add(
            &w.admin(),
            AddMarketplace {
                url: fx.market_url(),
                ref_name: None,
                subdir: None,
                approved_fingerprints: vec![fx.key.fingerprint.clone()],
                accept_unsigned: false,
            },
        )
        .await
        .unwrap();
}

/// Publishes a second index revision with more versions and refreshes the marketplace.
async fn republish(w: &World, fx: &Fixture, versions: &[&Released]) {
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(versions)]);
    w.plugins
        .marketplace_refresh(&w.admin(), MARKET, Default::default())
        .await
        .unwrap();
}

async fn plan(w: &World, version: Option<&str>) -> Result<InstallPlan, PluginsError> {
    w.plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: MARKET.into(),
                id: ID.into(),
                version: version.map(str::to_owned),
            },
        )
        .await
}

async fn install_with(w: &World, projects: Vec<Uuid>) -> Result<PluginView, PluginsError> {
    let p = plan(w, None).await?;
    let out = w
        .plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: ID.into(),
                version: None,
                approve: Some(p.plan_digest),
                projects,
            },
        )
        .await?;
    match out {
        InstallOutcome::Installed { plugin } => Ok(plugin),
        other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
    }
}

async fn install(w: &World) -> PluginView {
    install_with(w, Vec::new()).await.unwrap()
}

async fn upgrade(w: &World, version: &str, approve: bool) -> Result<PluginView, PluginsError> {
    let digest = if approve {
        Some(plan(w, Some(version)).await?.plan_digest)
    } else {
        None
    };
    match w
        .plugins
        .plugin_upgrade(
            &w.admin(),
            ID,
            UpgradeRequest {
                version: Some(version.to_owned()),
                approve: digest,
            },
        )
        .await?
    {
        InstallOutcome::Installed { plugin } => Ok(plugin),
        other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
    }
}

async fn scalar(w: &World, sql: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

async fn generation(w: &World) -> i64 {
    scalar(
        w,
        &format!("SELECT service_generation FROM plugins.plugin WHERE id = '{ID}'"),
    )
    .await
}

async fn live_credentials(w: &World) -> i64 {
    scalar(
        w,
        &format!(
            "SELECT count(*) FROM plugins.service_credential WHERE plugin_id = '{ID}' AND revoked_at IS NULL"
        ),
    )
    .await
}

fn creds(v: &PluginView) -> &wrapt_plugins_api::ServiceCredentials {
    v.credentials.as_ref().expect("credentials are shown")
}

/// A one-version marketplace with the service at `svc`.
async fn one_version(w: &World, svc: &FakeService, p: Value) -> (Fixture, Released) {
    let fx = Fixture::new();
    let v1 = fx.release(release("1.0.0", &svc.endpoint(), p));
    market(w, &fx, &[&v1]).await;
    (fx, v1)
}

#[tokio::test]
async fn the_plan_of_a_service_plugin_is_installable_and_shows_the_endpoint_and_collections() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &["revenue"])).await;
    let p = plan(&w, None).await.unwrap();
    assert_eq!(p.outcome, PlanOutcome::Installable);
    assert_eq!(p.tier, "service");
    assert_eq!(p.endpoint, Some(svc.endpoint()));
    assert_eq!(p.data_collections.len(), 1);
    assert_eq!(p.data_collections[0].name, "state");
    assert_eq!(p.data_collections[0].data_class, "internal");
    assert!(p.requires_approval);
}

#[tokio::test]
async fn install_mints_exactly_the_approved_permissions_and_shows_the_credentials_once() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &["revenue"])).await;
    let project = Uuid::now_v7();
    let view = install_with(&w, vec![project]).await.unwrap();
    let c = creds(&view);
    assert!(c.token.starts_with("hrn_plg_"));
    assert!(c.signing_secret.starts_with("whsec_"));
    assert_eq!(view.state, PluginState::Enabled);
    // The account holds the approved scopes, classes and the admin's projects, and nothing else.
    let live = w.identity.live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].spec.plugin_id, ID);
    assert_eq!(live[0].spec.scopes, ["notes:read"]);
    assert_eq!(live[0].spec.data_classes, ["revenue"]);
    assert_eq!(live[0].spec.projects, [project]);
    assert_eq!(live[0].token, c.token);
    // The link row: the plugin id of a token comes from here.
    let row: (Uuid, String, Option<String>, Vec<Uuid>) = sqlx::query_as(
        "SELECT service_account_id, token_prefix, signing_secret_ref, project_ids \
         FROM plugins.service_credential WHERE plugin_id = $1 AND revoked_at IS NULL",
    )
    .bind(ID)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(row.0, live[0].id);
    assert_eq!(row.1, c.token_prefix);
    assert_eq!(row.3, [project]);
    // The secret is sealed: what is stored is not the secret and opens to it.
    let sealed = row.2.unwrap();
    assert!(!sealed.contains(&c.signing_secret));
    assert_eq!(w.vault.open(ID, &sealed).await.unwrap(), c.signing_secret);
    // A later read shows no credentials; the token is in no table.
    let again = w.plugins.get(&w.admin(), ID).await.unwrap();
    assert!(again.credentials.is_none());
    let leaked: i64 = sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM plugins.service_credential WHERE token_prefix = $1 \
                 AND signing_secret_ref LIKE '%' || $2 || '%') \
              + (SELECT count(*) FROM audit.entry WHERE details::text LIKE '%' || $1 || '%' \
                 OR details::text LIKE '%' || $2 || '%')",
    )
    .bind(&c.token)
    .bind(&c.signing_secret)
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(leaked, 0);
}

#[tokio::test]
async fn an_install_without_the_reviewed_digest_mints_nothing() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &[])).await;
    let e = w
        .plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: ID.into(),
                version: None,
                approve: None,
                projects: Vec::new(),
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    assert!(w.identity.all().is_empty());
}

#[tokio::test]
async fn a_failed_mint_fails_the_install_and_leaves_no_plugin() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &[])).await;
    w.identity.fail_create.store(true, Ordering::SeqCst);
    let e = install_with(&w, Vec::new()).await.unwrap_err();
    assert!(matches!(e, PluginsError::Internal), "{e:?}");
    assert_eq!(
        scalar(
            &w,
            &format!("SELECT count(*) FROM plugins.plugin WHERE id = '{ID}'")
        )
        .await,
        0
    );
    // And it can be installed afterwards.
    install(&w).await;
}

#[tokio::test]
async fn a_service_plugin_is_refused_without_identity_and_a_runner_stays_refused() {
    // No service-tier pieces in the process: refused as before.
    let w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &[])).await;
    let e = plan(&w, None).await.unwrap_err();
    assert_eq!(code(&e), "service_tier_unsupported");
    // A runner (kind runner, tier service) is refused even where service plugins install (A4).
    let w = world().await;
    let fx = Fixture::new();
    let r = fx.release(
        Release::content("acme-runner", "1.0.0")
            .tier("service")
            .kind("runner"),
    );
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&r])]);
    w.plugins
        .marketplace_add(
            &w.admin(),
            AddMarketplace {
                url: fx.market_url(),
                ref_name: None,
                subdir: None,
                approved_fingerprints: vec![fx.key.fingerprint.clone()],
                accept_unsigned: false,
            },
        )
        .await
        .unwrap();
    let e = w
        .plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: MARKET.into(),
                id: "acme-runner".into(),
                version: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "service_tier_unsupported");
    assert!(w.identity.all().is_empty());
}

#[tokio::test]
async fn rotation_replaces_the_token_and_the_secret_and_the_old_token_stops() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &["revenue"])).await;
    let project = Uuid::now_v7();
    let first = install_with(&w, vec![project]).await.unwrap();
    let before = generation(&w).await;
    let rotated = w.plugins.rotate_credentials(&w.admin(), ID).await.unwrap();
    let (a, b) = (creds(&first), creds(&rotated));
    assert_ne!(a.token, b.token);
    assert_ne!(a.signing_secret, b.signing_secret);
    assert!(!w.identity.token_live(&a.token), "the old token is revoked");
    assert!(w.identity.token_live(&b.token));
    assert_eq!(live_credentials(&w).await, 1);
    assert_eq!(generation(&w).await, before + 1);
    // The new account holds the same approved permissions and projects.
    let live = w.identity.live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].spec.scopes, ["notes:read"]);
    assert_eq!(live[0].spec.projects, [project]);
    // Only an admin session rotates; a member, a guest and an agent are refused.
    for cx in [w.member(), w.guest(), w.agent()] {
        let e = w.plugins.rotate_credentials(&cx, ID).await.unwrap_err();
        assert!(matches!(e, PluginsError::Forbidden), "{e:?}");
    }
    // Rotation needs an enabled service plugin.
    w.plugins.disable(&w.admin(), ID).await.unwrap();
    let e = w
        .plugins
        .rotate_credentials(&w.admin(), ID)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_invalid_state");
    let e = w
        .plugins
        .rotate_credentials(&w.admin(), "meetings")
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_invalid_state");
    let e = w
        .plugins
        .rotate_credentials(&w.admin(), "nope")
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::NotFound), "{e:?}");
}

#[tokio::test]
async fn an_upgrade_that_widens_replaces_the_token_and_one_that_narrows_keeps_it() {
    let w = world().await;
    let svc = FakeService::start().await;
    let fx = Fixture::new();
    let v1 = fx.release(release(
        "1.0.0",
        &svc.endpoint(),
        perms(&["notes:read"], &["revenue"]),
    ));
    market(&w, &fx, &[&v1]).await;
    let first = install(&w).await;
    let account = w.identity.live()[0].id;

    // 1.1.0 adds a scope: a widening. The old token is revoked, a new one is shown.
    let v2 = fx.release(release(
        "1.1.0",
        &svc.endpoint(),
        perms(&["notes:read", "tasks:read"], &["revenue"]),
    ));
    republish(&w, &fx, &[&v1, &v2]).await;
    assert!(plan(&w, Some("1.1.0")).await.unwrap().widened);
    // Without the approval nothing changes.
    let e = upgrade(&w, "1.1.0", false).await.unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    assert!(w.identity.token_live(&creds(&first).token));
    let before = generation(&w).await;
    let widened = upgrade(&w, "1.1.0", true).await.unwrap();
    assert!(!w.identity.token_live(&creds(&first).token));
    assert!(w.identity.token_live(&creds(&widened).token));
    assert_eq!(w.identity.live().len(), 1);
    assert_ne!(w.identity.live()[0].id, account);
    assert_eq!(
        w.identity.live()[0].spec.scopes,
        ["notes:read", "tasks:read"]
    );
    assert_eq!(generation(&w).await, before + 1);
    assert_eq!(live_credentials(&w).await, 1);

    // 1.2.0 drops a scope and a class: a narrowing. The token stays, narrowed, nothing shown.
    let kept = w.identity.live()[0].clone();
    let v3 = fx.release(release(
        "1.2.0",
        &svc.endpoint(),
        perms(&["tasks:read"], &[]),
    ));
    republish(&w, &fx, &[&v1, &v2, &v3]).await;
    let p = plan(&w, Some("1.2.0")).await.unwrap();
    assert!(!p.widened);
    let narrowed = upgrade(&w, "1.2.0", true).await.unwrap();
    assert!(narrowed.credentials.is_none());
    let live = w.identity.live();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].id, kept.id);
    assert_eq!(live[0].token, kept.token);
    assert_eq!(live[0].spec.scopes, ["tasks:read"]);
    assert!(live[0].spec.data_classes.is_empty());
    assert_eq!(
        generation(&w).await,
        before + 1,
        "a narrowing revokes nothing"
    );
}

#[tokio::test]
async fn a_changed_endpoint_widens_even_with_auto_approval_and_replaces_the_token() {
    let w = world().await;
    let svc = FakeService::start().await;
    let other = FakeService::start().await;
    let fx = Fixture::new();
    let p = perms(&["notes:read"], &[]);
    let v1 = fx.release(release("1.0.0", &svc.endpoint(), p.clone()));
    market(&w, &fx, &[&v1]).await;
    let first = install(&w).await;
    w.policy.auto_approve.store(true, Ordering::SeqCst);

    // Same permissions, same endpoint: an unwidened upgrade needs no approval and keeps the token.
    let same = fx.release(release("1.0.1", &svc.endpoint(), p.clone()));
    republish(&w, &fx, &[&v1, &same]).await;
    let plan_same = plan(&w, Some("1.0.1")).await.unwrap();
    assert!(!plan_same.widened);
    assert!(!plan_same.requires_approval);
    let kept = upgrade(&w, "1.0.1", false).await.unwrap();
    assert!(kept.credentials.is_none());
    assert!(w.identity.token_live(&creds(&first).token));

    // A different port: a widening that needs approval and revokes the token.
    let moved = fx.release(release("1.1.0", &other.endpoint(), p.clone()));
    republish(&w, &fx, &[&v1, &same, &moved]).await;
    let plan_moved = plan(&w, Some("1.1.0")).await.unwrap();
    assert!(plan_moved.widened);
    assert!(plan_moved.requires_approval);
    let change = plan_moved.permission_diff.unwrap().endpoint.unwrap();
    assert_ne!(change.from, change.to);
    let e = upgrade(&w, "1.1.0", false).await.unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    let after = upgrade(&w, "1.1.0", true).await.unwrap();
    assert!(!w.identity.token_live(&creds(&first).token));
    assert!(w.identity.token_live(&creds(&after).token));

    // A different host (127.0.0.2) and a different scheme are changes too.
    let port = other.addr.port();
    for (version, endpoint) in [
        ("1.2.0", format!("http://127.0.0.2:{port}")),
        ("1.3.0", format!("https://127.0.0.1:{port}")),
        ("1.4.0", format!("http://127.0.0.1:{port}/api")),
    ] {
        let r = fx.release(release(version, &endpoint, p.clone()));
        let mut all = vec![&v1, &same, &moved];
        all.push(&r);
        republish(&w, &fx, &all).await;
        // Each is compared with what is installed (1.1.0), so each widens.
        let pl = plan(&w, Some(version)).await.unwrap();
        assert!(pl.widened, "{version}");
        assert!(pl.permission_diff.unwrap().endpoint.is_some(), "{version}");
    }
}

#[tokio::test]
async fn the_digest_covers_the_endpoint() {
    let w = world().await;
    let a = FakeService::start().await;
    let b = FakeService::start().await;
    let fx = Fixture::new();
    // The same plugin id, version, commit and hash cannot differ in endpoint, so compare the
    // digest function the plan uses: the endpoint is part of what is approved.
    let p = wrapt_plugin_sdk::manifest::Permissions::default();
    let d = |e: &str| {
        wrapt_plugin_sdk::marketplace::plan_digest_with_endpoint(ID, "1.0.0", "c", "h", &p, Some(e))
    };
    assert_ne!(d(&a.endpoint()), d(&b.endpoint()));
    assert_eq!(d(&a.endpoint()), d(&a.endpoint()));
    let _ = (&w, &fx);
}

#[tokio::test]
async fn disable_remove_enable_and_purge_follow_the_token() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &["revenue"])).await;
    let project = Uuid::now_v7();
    let first = install_with(&w, vec![project]).await.unwrap();
    let g0 = generation(&w).await;

    // Disable: the token is revoked, the generation moves, queued deliveries are cancelled.
    sqlx::query(
        "INSERT INTO plugins.webhook_delivery (id, plugin_id, event_id, event_type, generation) \
         VALUES ($1, $2, $3, 'notes.page.updated', $4)",
    )
    .bind(Uuid::now_v7())
    .bind(ID)
    .bind(Uuid::now_v7())
    .bind(g0)
    .execute(w.test.admin())
    .await
    .unwrap();
    let off = w.plugins.disable(&w.admin(), ID).await.unwrap();
    assert_eq!(off.state, PluginState::Disabled);
    assert!(off.credentials.is_none());
    assert!(!w.identity.token_live(&creds(&first).token));
    assert_eq!(live_credentials(&w).await, 0);
    assert_eq!(generation(&w).await, g0 + 1);
    assert_eq!(
        scalar(
            &w,
            &format!(
                "SELECT count(*) FROM plugins.webhook_delivery WHERE plugin_id = '{ID}' AND status = 'cancelled'"
            )
        )
        .await,
        1
    );

    // Enable mints again, for the same approved permissions and projects, and shows it once.
    let on = w.plugins.enable(&w.admin(), ID).await.unwrap();
    assert_eq!(on.state, PluginState::Enabled);
    let again = creds(&on).clone();
    assert_ne!(again.token, creds(&first).token);
    assert!(w.identity.token_live(&again.token));
    let live = w.identity.live();
    assert_eq!(live[0].spec.scopes, ["notes:read"]);
    assert_eq!(live[0].spec.projects, [project]);
    assert_eq!(live_credentials(&w).await, 1);
    // A second enable is a no-op and mints nothing.
    let noop = w.plugins.enable(&w.admin(), ID).await.unwrap();
    assert!(noop.credentials.is_none());
    assert!(w.identity.token_live(&again.token));

    // Remove revokes too; a purge deletes the rows.
    let removed = w.plugins.remove(&w.admin(), ID).await.unwrap();
    assert_eq!(removed.state, PluginState::Maintenance);
    assert!(!w.identity.token_live(&again.token));
    assert!(w.identity.live().is_empty());
    sqlx::query(
        "INSERT INTO plugins.plugin_data (plugin_id, project_id, collection, key, doc) \
         VALUES ($1, $2, 'state', 'k', '{}')",
    )
    .bind(ID)
    .bind(project)
    .execute(w.test.admin())
    .await
    .unwrap();
    // A legal hold keeps the data and the plugin in maintenance.
    w.safeguards
        .blockers
        .lock()
        .unwrap()
        .push(wrapt_plugins_api::PurgeBlocker::LegalHold { count: 1 });
    let e = w.plugins.purge(&w.admin(), ID, ID).await.unwrap_err();
    assert!(matches!(e, PluginsError::PurgeBlocked(_)), "{e:?}");
    assert_eq!(
        scalar(&w, "SELECT count(*) FROM plugins.plugin_data").await,
        1
    );
    w.safeguards.blockers.lock().unwrap().clear();
    let purged = w.plugins.purge(&w.admin(), ID, ID).await.unwrap();
    assert_eq!(purged.state, PluginState::Purged);
    for table in ["plugin_data", "webhook_delivery", "service_credential"] {
        assert_eq!(
            scalar(
                &w,
                &format!("SELECT count(*) FROM plugins.{table} WHERE plugin_id = '{ID}'")
            )
            .await,
            0,
            "{table}"
        );
    }
}

#[tokio::test]
async fn a_failed_revoke_keeps_the_plugin_enabled_with_its_state_unchanged() {
    let w = world().await;
    let svc = FakeService::start().await;
    let _fx = one_version(&w, &svc, perms(&["notes:read"], &[])).await;
    let first = install(&w).await;
    w.identity.fail_revoke.store(true, Ordering::SeqCst);
    let e = w.plugins.disable(&w.admin(), ID).await.unwrap_err();
    assert!(matches!(e, PluginsError::Internal), "{e:?}");
    let v = w.plugins.get(&w.admin(), ID).await.unwrap();
    assert_eq!(v.state, PluginState::Enabled);
    assert!(w.identity.token_live(&creds(&first).token));
    // Retrying works.
    w.plugins.disable(&w.admin(), ID).await.unwrap();
    assert!(!w.identity.token_live(&creds(&first).token));
}

#[tokio::test]
async fn chain_enable_revokes_earlier_tokens_when_a_later_step_fails() {
    use wrapt_plugins_api::PluginEnableRequest;
    // `acme-two` requires `acme-sync`; both are switched off, then enabling `acme-two` with its
    // requirement mints `acme-sync`'s token first and fails on `acme-two`'s.
    let mut s = support::service::Sw::start(support::service::perms(&[], &[])).await;
    s.add_plugin_requiring(
        "acme-two",
        support::service::perms(&[], &[]),
        &[(ID, "^1.0")],
    )
    .await;
    let cx = s.w.admin();
    s.w.plugins.disable(&cx, "acme-two").await.unwrap();
    s.w.plugins.disable(&cx, ID).await.unwrap();
    assert!(s.w.identity.live().is_empty());
    let accounts_before = s.w.identity.all().len();
    s.w.identity.fail_create_after.store(1, Ordering::SeqCst);
    let e =
        s.w.plugins
            .enable_with(
                &cx,
                "acme-two",
                &PluginEnableRequest {
                    with_requirements: Some(vec![ID.to_owned()]),
                    restore: None,
                },
            )
            .await
            .unwrap_err();
    assert!(matches!(e, PluginsError::Internal), "{e:?}");
    // The first token was minted during the call and must be gone again.
    assert_eq!(s.w.identity.all().len(), accounts_before + 1);
    assert!(
        s.w.identity.live().is_empty(),
        "a token minted by the failed call is still live: {:?}",
        s.w.identity.live()
    );
    assert_eq!(s.w.state_of(ID).await, "disabled");
    assert_eq!(s.w.state_of("acme-two").await, "disabled");
}

/// A release that adds the field `acme-sync.score` of `field_type` to people (ADR-0126 section 7).
fn scoring(version: &str, endpoint: &str, field_type: &str) -> Release {
    release(version, endpoint, perms(&["notes:read"], &["revenue"])).raw_manifest(json!({
        "plugin": {
            "id": ID, "name": ID, "version": version, "kind": "connector", "tier": "service",
            "license": "Apache-2.0", "removable": true, "core": false,
            "repository": "https://git.example/wrapt-plugins/acme-sync",
        },
        "compat": {"wrapt": ">=1.0, <2", "plugin_api": "1"},
        "dependencies": {"optional": {"directory": ">=0.1, <1"}},
        "service": {"endpoint": endpoint},
        "provides": {"directory": {"attributes": [{
            "key": "acme-sync.score", "entity": "person", "label": "Score", "type": field_type,
        }]}},
        "permissions": perms(&["notes:read"], &["revenue"]),
    }))
}

/// The values of a field stay stored when a plugin is upgraded, so its type cannot change; a
/// field of another type is a new field.
#[tokio::test]
async fn an_upgrade_that_changes_the_type_of_a_directory_field_is_refused() {
    let w = world().await;
    let svc = FakeService::start().await;
    let fx = Fixture::new();
    let v1 = fx.release(scoring("1.0.0", &svc.endpoint(), "number"));
    market(&w, &fx, &[&v1]).await;
    install(&w).await;
    let v2 = fx.release(scoring("1.1.0", &svc.endpoint(), "text"));
    republish(&w, &fx, &[&v1, &v2]).await;
    let e = plan(&w, Some("1.1.0")).await.unwrap_err();
    assert_eq!(code(&e), "directory_key_type_changed");
    let e = upgrade(&w, "1.1.0", false).await.unwrap_err();
    assert_eq!(code(&e), "directory_key_type_changed");
    let v3 = fx.release(scoring("1.2.0", &svc.endpoint(), "number"));
    republish(&w, &fx, &[&v1, &v2, &v3]).await;
    upgrade(&w, "1.2.0", true).await.unwrap();
}

/// A field cannot be dropped and come back with another type: the values of the first one would
/// still be stored. So a version without a field the plugin added is refused as well.
#[tokio::test]
async fn an_upgrade_that_drops_a_directory_field_is_refused() {
    let w = world().await;
    let svc = FakeService::start().await;
    let fx = Fixture::new();
    let numbers = fx.release(scoring("1.0.0", &svc.endpoint(), "number"));
    market(&w, &fx, &[&numbers]).await;
    install(&w).await;
    let without = fx.release(release(
        "1.1.0",
        &svc.endpoint(),
        perms(&["notes:read"], &["revenue"]),
    ));
    let texts = fx.release(scoring("1.2.0", &svc.endpoint(), "text"));
    republish(&w, &fx, &[&numbers, &without, &texts]).await;
    let e = plan(&w, Some("1.1.0")).await.unwrap_err();
    assert_eq!(code(&e), "directory_key_removed");
    let e = upgrade(&w, "1.1.0", false).await.unwrap_err();
    assert_eq!(code(&e), "directory_key_removed");
    let e = upgrade(&w, "1.2.0", false).await.unwrap_err();
    assert_eq!(code(&e), "directory_key_type_changed");
}
