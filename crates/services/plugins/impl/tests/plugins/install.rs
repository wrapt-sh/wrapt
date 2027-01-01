//! Plan, install and upgrade (PL3b T5, ADR-0115 sections 4 and 5, D2 to D8, D13) against local git
//! fixtures and a real database. No network. Needs `WRAPT_TEST_DATABASE_URL`, `git` and
//! `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use support::World;
use support::market::{Fixture, IndexOpts, Release, Released, Tag, sh};
use wrapt_plugins_api::{
    AddMarketplace, InstallOutcome, InstallPlan, InstallRequest, MarketplacesService, PlanOutcome,
    PlanRequest, PluginInstallService, PluginState, PluginsError, PluginsService,
    RefreshMarketplace, UpgradeRequest,
};

const MARKET: &str = "example-market";

fn code(e: &PluginsError) -> &'static str {
    e.module_code().unwrap_or("none")
}

async fn world() -> World {
    let w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

/// Adds the fixture's marketplace the way an admin would: signed ones with the key approved.
async fn add_market(w: &World, fx: &Fixture, opts: &IndexOpts) {
    let signed = !opts.listed_keys.is_empty();
    w.plugins
        .marketplace_add(
            &w.admin(),
            AddMarketplace {
                url: fx.market_url(),
                ref_name: None,
                subdir: None,
                approved_fingerprints: if signed {
                    vec![fx.key.fingerprint.clone()]
                } else {
                    Vec::new()
                },
                accept_unsigned: !signed,
            },
        )
        .await
        .unwrap();
}

/// A signed marketplace listing the given plugins (each a list of versions of one plugin).
async fn signed_market(w: &World, plugins: &[&[&Released]], fx: &Fixture) -> IndexOpts {
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, plugins.iter().map(|p| fx.entry(p)).collect());
    add_market(w, fx, &opts).await;
    opts
}

async fn refresh(w: &World, id: &str) {
    w.plugins
        .marketplace_refresh(&w.admin(), id, RefreshMarketplace::default())
        .await
        .unwrap();
}

fn plan_req(id: &str, version: Option<&str>) -> PlanRequest {
    PlanRequest {
        marketplace: MARKET.into(),
        id: id.into(),
        version: version.map(str::to_owned),
    }
}

async fn plan(w: &World, id: &str, version: Option<&str>) -> Result<InstallPlan, PluginsError> {
    w.plugins
        .plugin_plan(&w.admin(), plan_req(id, version))
        .await
}

fn install_req(id: &str, version: Option<&str>, approve: Option<&str>) -> InstallRequest {
    InstallRequest {
        marketplace: MARKET.into(),
        id: id.into(),
        version: version.map(str::to_owned),
        approve: approve.map(str::to_owned),
        projects: Vec::new(),
    }
}

/// Plans and installs with the plan's own digest, as the admin does after reviewing it.
async fn install(w: &World, id: &str) -> Result<InstallOutcome, PluginsError> {
    install_version(w, id, None).await
}

async fn install_version(
    w: &World,
    id: &str,
    version: Option<&str>,
) -> Result<InstallOutcome, PluginsError> {
    let p = plan(w, id, version).await?;
    w.plugins
        .plugin_install(&w.admin(), install_req(id, version, Some(&p.plan_digest)))
        .await
}

async fn upgrade(
    w: &World,
    id: &str,
    version: Option<&str>,
    approve: bool,
) -> Result<InstallOutcome, PluginsError> {
    let digest = if approve {
        Some(plan(w, id, version).await?.plan_digest)
    } else {
        None
    };
    w.plugins
        .plugin_upgrade(
            &w.admin(),
            id,
            UpgradeRequest {
                version: version.map(str::to_owned),
                approve: digest,
            },
        )
        .await
}

fn installed(o: InstallOutcome) -> wrapt_plugins_api::PluginView {
    match o {
        InstallOutcome::Installed { plugin } => plugin,
        other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("expected installed: {other:?}"),
    }
}

async fn count(w: &World, sql: &'static str) -> i64 {
    sqlx::query_scalar(sql)
        .fetch_one(w.test.admin())
        .await
        .unwrap()
}

fn by_hash(w: &World, r: &Released) -> std::path::PathBuf {
    w.policy.store.path().join("by-hash").join(&r.sha256)
}

/// A mutated copy of an index entry's first version, for index-vs-reality mismatches.
fn tweak(mut entry: Value, edit: impl FnOnce(&mut Value)) -> Value {
    edit(&mut entry);
    entry
}

fn perms(scopes: &[&str]) -> Value {
    json!({"scopes": scopes})
}

// Install --------------------------------------------------------------------------------------

#[tokio::test]
async fn a_content_plugin_installs_and_its_files_land_in_the_store_dir() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let plugin = installed(install(&w, "acme-theme").await.unwrap());
    assert_eq!(plugin.id, "acme-theme");
    assert_eq!(plugin.version, "1.0.0");
    assert_eq!(plugin.state, PluginState::Enabled);
    assert_eq!(plugin.marketplace, MARKET);
    assert_eq!(plugin.tier, "content");
    assert!(plugin.removable, "the stored manifest feeds the lifecycle");
    let css = by_hash(&w, &v1).join("skins/theme.css");
    assert_eq!(
        std::fs::read_to_string(css).unwrap(),
        "--accent: #3366ff;\n"
    );
    assert!(
        w.policy
            .store
            .path()
            .join("by-hash")
            .read_dir()
            .unwrap()
            .count()
            == 1
    );
    let staged = w.policy.store.path().join(".staging");
    assert!(
        !staged.exists() || staged.read_dir().unwrap().count() == 0,
        "the staging directory is removed"
    );
    let rows = sqlx::query(
        "SELECT v.\"commit\", v.sha256, v.manifest <> '{}'::jsonb AS has_manifest, \
                v.compat <> '{}'::jsonb AS has_compat, a.approved_by, a.permissions \
         FROM plugins.plugin_version v JOIN plugins.approval a USING (plugin_id, version) \
         WHERE v.plugin_id = 'acme-theme'",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    use sqlx::Row;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].get::<String, _>("commit"), v1.commit);
    assert_eq!(rows[0].get::<String, _>("sha256"), v1.sha256);
    assert!(rows[0].get::<bool, _>("has_manifest") && rows[0].get::<bool, _>("has_compat"));
    assert_eq!(
        rows[0].get::<uuid::Uuid, _>("approved_by"),
        support::MAYA.as_uuid()
    );
    // A recreated service sees the plugin and its manifest (no in-memory state).
    let again = w.rebuilt().get(&w.admin(), "acme-theme").await.unwrap();
    assert!(again.removable);
}

#[tokio::test]
async fn an_install_writes_install_and_approve_audit_events() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let before = w.audit_actions().await.len();
    install(&w, "acme-theme").await.unwrap();
    let actions = w.audit_actions().await;
    assert_eq!(&actions[before..], ["plugins.install", "plugins.approve"]);
    let d = w.audit_details("plugins.install").await;
    assert_eq!(d["plugin"], "acme-theme");
    assert!(
        d.get("commit").is_none() && d.get("sha256").is_none(),
        "hex digests can look like phone numbers to the audit content gate"
    );
    assert_eq!(d["tag_signature_verified"], true);
}

#[tokio::test]
async fn a_plan_lists_the_pins_the_signatures_and_the_permissions_and_writes_nothing() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 =
        fx.release(Release::content("acme-theme", "1.0.0").permissions(perms(&["notes:read"])));
    signed_market(&w, &[&[&v1]], &fx).await;
    let before = w.audit_actions().await.len();
    let p = plan(&w, "acme-theme", None).await.unwrap();
    assert_eq!(p.plugin_id, "acme-theme");
    assert_eq!(p.version, "1.0.0");
    assert_eq!(
        (p.commit.as_str(), p.sha256.as_str()),
        (v1.commit.as_str(), v1.sha256.as_str())
    );
    assert_eq!((p.tier.as_str(), p.kind.as_str()), ("content", "skin"));
    assert!(p.signature.marketplace_signed && p.signature.tag_signature_verified);
    assert_eq!(p.signature.tag.as_deref(), Some("v1.0.0"));
    assert_eq!(p.permissions["scopes"], json!(["notes:read"]));
    assert!(p.requires_approval && p.installed_version.is_none() && p.permission_diff.is_none());
    assert_eq!(p.outcome, PlanOutcome::Installable);
    assert_eq!(p.plan_digest.len(), 64);
    assert_eq!(count(&w, "SELECT count(*) FROM plugins.plugin").await, 16);
    assert_eq!(w.audit_actions().await.len(), before);
    assert!(!w.policy.store.path().join("by-hash").exists());
}

#[tokio::test]
async fn an_install_without_approval_is_refused_with_the_plan() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = w
        .plugins
        .plugin_install(&w.admin(), install_req("acme-theme", None, None))
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    let PluginsError::Refused { details, .. } = e else {
        panic!("refused")
    };
    let details = details.unwrap();
    assert_eq!(details["plugin_id"], "acme-theme");
    assert_eq!(details["plan_digest"].as_str().unwrap().len(), 64);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'acme-theme'"
        )
        .await,
        0
    );
    assert!(
        !w.policy.store.path().join("by-hash").exists(),
        "nothing is published unapproved"
    );
    assert_eq!(
        w.audit_details("plugins.refused").await["code"],
        "permission_review_required"
    );
}

#[tokio::test]
async fn a_wrong_digest_is_refused_like_a_missing_one() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = w
        .plugins
        .plugin_install(
            &w.admin(),
            install_req("acme-theme", None, Some(&"0".repeat(64))),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
}

#[tokio::test]
async fn a_digest_from_before_the_index_changed_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let opts = signed_market(&w, &[&[&v1]], &fx).await;
    let old = plan(&w, "acme-theme", None).await.unwrap();
    let v2 = fx.release(Release::content("acme-theme", "1.1.0"));
    fx.publish(&opts, vec![fx.entry(&[&v1, &v2])]);
    refresh(&w, MARKET).await;
    let e = w
        .plugins
        .plugin_install(
            &w.admin(),
            install_req("acme-theme", None, Some(&old.plan_digest)),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    let PluginsError::Refused { details, .. } = e else {
        panic!("refused")
    };
    assert_eq!(details.unwrap()["version"], "1.1.0");
}

#[tokio::test]
async fn a_tag_moved_to_another_commit_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let moved = fx.move_signed_tag("plugin-repo", "v1.0.0");
    assert_ne!(moved, v1.commit);
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "commit_mismatch");
}

#[tokio::test]
async fn a_wrong_content_hash_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    let entry = tweak(fx.entry(&[&v1]), |e| {
        e["versions"][0]["sha256"] = json!("0".repeat(64));
    });
    fx.publish(&opts, vec![entry]);
    add_market(&w, &fx, &opts).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "hash_mismatch");
}

#[tokio::test]
async fn a_tag_signed_by_another_key_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::SignedByOther));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "tag_signature_invalid");
}

#[tokio::test]
async fn an_unsigned_tag_in_a_signed_marketplace_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::Unsigned));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "tag_unsigned");
}

#[tokio::test]
async fn a_tagless_entry_in_a_signed_marketplace_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::None));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "tag_unsigned");
}

#[tokio::test]
async fn an_unsigned_tagless_monorepo_entry_installs_by_commit() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(
        Release::content("mono-theme", "0.3.0")
            .subdir("plugins/mono-theme")
            .tag(Tag::None),
    );
    let opts = IndexOpts::unsigned(MARKET);
    fx.publish(&opts, vec![fx.entry(&[&v1])]);
    add_market(&w, &fx, &opts).await;
    let p = plan(&w, "mono-theme", None).await.unwrap();
    assert!(!p.signature.marketplace_signed && !p.signature.tag_signature_verified);
    assert_eq!(p.signature.tag, None);
    installed(install(&w, "mono-theme").await.unwrap());
    // The subdirectory is the plugin's root in the store.
    assert!(by_hash(&w, &v1).join("skins/theme.css").is_file());
    assert!(by_hash(&w, &v1).join("wrapt-plugin.json").is_file());
}

#[tokio::test]
async fn an_unsigned_marketplace_still_pins_the_tag_to_the_commit() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::Unsigned));
    let opts = IndexOpts::unsigned(MARKET);
    fx.publish(&opts, vec![fx.entry(&[&v1])]);
    add_market(&w, &fx, &opts).await;
    assert!(plan(&w, "acme-theme", None).await.is_ok());
    fx.release(Release::content("acme-theme", "9.9.9").tag(Tag::None));
    sh(
        &fx.plugin_repo,
        "git",
        &[
            "-c",
            "tag.gpgsign=false",
            "tag",
            "-f",
            "-a",
            "-m",
            "moved",
            "v1.0.0",
        ],
    );
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "commit_mismatch");
}

#[tokio::test]
async fn a_yanked_version_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").yanked());
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-theme", Some("1.0.0")).await.unwrap_err();
    assert_eq!(code(&e), "version_yanked");
}

#[tokio::test]
async fn an_incompatible_version_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").compat(">=5, <6"));
    signed_market(&w, &[&[&v1]], &fx).await;
    for version in [Some("1.0.0"), None] {
        let e = plan(&w, "acme-theme", version).await.unwrap_err();
        assert_eq!(code(&e), "version_incompatible");
        let sentence = e.to_string();
        assert!(
            sentence.contains("acme-theme 1.0.0 needs Wrapt >=5, <6. This is Wrapt "),
            "{sentence}"
        );
    }
}

#[tokio::test]
async fn a_manifest_that_excludes_the_core_is_a_mismatch_with_the_index() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").compat(">=5, <6"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    // The index claims compatibility that the plugin's own manifest does not.
    let entry = tweak(fx.entry(&[&v1]), |e| {
        e["versions"][0]["compat"]["wrapt"] = json!(">=1.0, <2");
    });
    fx.publish(&opts, vec![entry]);
    add_market(&w, &fx, &opts).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "manifest_mismatch");
    assert!(e.to_string().contains("compat.workplace"), "{e}");
}

#[tokio::test]
async fn a_manifest_of_another_kind_than_the_index_is_a_mismatch() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    let entry = tweak(fx.entry(&[&v1]), |e| e["kind"] = json!("harness"));
    fx.publish(&opts, vec![entry]);
    add_market(&w, &fx, &opts).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "manifest_mismatch");
    assert!(e.to_string().contains("plugin.kind"), "{e}");
}

#[tokio::test]
async fn a_manifest_with_other_key_prefixes_than_the_index_is_a_mismatch() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(
        Release::content("acme-mod", "1.0.0")
            .tier("native")
            .kind("module")
            .prefixes(&["ACM"]),
    );
    let opts = IndexOpts::signed(MARKET, &fx.key);
    let entry = tweak(fx.entry(&[&v1]), |e| e["prefixes"] = json!(["ACX"]));
    fx.publish(&opts, vec![entry]);
    add_market(&w, &fx, &opts).await;
    let e = plan(&w, "acme-mod", None).await.unwrap_err();
    assert_eq!(code(&e), "manifest_mismatch");
    assert!(e.to_string().contains("native.key_prefixes"), "{e}");
}

#[tokio::test]
async fn a_missing_manifest_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    // The entry points at a subdirectory that has no manifest.
    let opts = IndexOpts::signed(MARKET, &fx.key);
    let entry = tweak(fx.entry(&[&v1]), |e| e["subdir"] = json!("skins"));
    let hash = wrapt_plugin_sdk::git::archive_hash(&fx.plugin_repo, &v1.commit, "skins").unwrap();
    let entry = tweak(entry, |e| e["versions"][0]["sha256"] = json!(hash));
    fx.publish(&opts, vec![entry]);
    add_market(&w, &fx, &opts).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "manifest_missing");
}

// Dependencies ---------------------------------------------------------------------------------

#[tokio::test]
async fn a_missing_requirement_is_refused_on_install_and_listed_in_the_plan() {
    let w = world().await;
    let fx = Fixture::new();
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", "^1"));
    signed_market(&w, &[&[&d]], &fx).await;
    let p = plan(&w, "needs-base", None).await.unwrap();
    assert_eq!(p.dependencies.len(), 1);
    assert_eq!(p.dependencies[0].id, "base-theme");
    assert!(!p.dependencies[0].satisfied && p.dependencies[0].installed.is_none());
    let e = w
        .plugins
        .plugin_install(
            &w.admin(),
            install_req("needs-base", None, Some(&p.plan_digest)),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_missing");
    assert!(e.to_string().contains("base-theme"));
}

#[tokio::test]
async fn a_disabled_requirement_counts_as_missing() {
    let w = world().await;
    let fx = Fixture::new();
    let b = fx.release(Release::content("base-theme", "1.0.0").repo("repo-b"));
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", "^1"));
    signed_market(&w, &[&[&b], &[&d]], &fx).await;
    install(&w, "base-theme").await.unwrap();
    w.plugins.disable(&w.admin(), "base-theme").await.unwrap();
    let e = install(&w, "needs-base").await.unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_missing");
}

#[tokio::test]
async fn an_installed_requirement_outside_the_range_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let b = fx.release(Release::content("base-theme", "1.0.0").repo("repo-b"));
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", ">=2"));
    signed_market(&w, &[&[&b], &[&d]], &fx).await;
    install(&w, "base-theme").await.unwrap();
    let p = plan(&w, "needs-base", None).await.unwrap();
    assert_eq!(p.dependencies[0].installed.as_deref(), Some("1.0.0"));
    assert!(!p.dependencies[0].satisfied);
    let e = install(&w, "needs-base").await.unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_incompatible");
}

#[tokio::test]
async fn a_requirement_that_is_installed_and_in_range_installs() {
    let w = world().await;
    let fx = Fixture::new();
    let b = fx.release(Release::content("base-theme", "1.2.0").repo("repo-b"));
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", "^1.1"));
    signed_market(&w, &[&[&b], &[&d]], &fx).await;
    install(&w, "base-theme").await.unwrap();
    let p = plan(&w, "needs-base", None).await.unwrap();
    assert!(p.dependencies[0].satisfied);
    installed(install(&w, "needs-base").await.unwrap());
    // The dependency now cannot be disabled.
    let e = w
        .plugins
        .disable(&w.admin(), "base-theme")
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::RequiredBy(_)), "{e:?}");
}

#[tokio::test]
async fn upgrading_a_dependency_past_a_dependents_range_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let b1 = fx.release(Release::content("base-theme", "1.0.0").repo("repo-b"));
    let b2 = fx.release(Release::content("base-theme", "2.0.0").repo("repo-b"));
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", "^1"));
    signed_market(&w, &[&[&b1, &b2], &[&d]], &fx).await;
    install_version(&w, "base-theme", Some("1.0.0"))
        .await
        .unwrap();
    install(&w, "needs-base").await.unwrap();
    let e = upgrade(&w, "base-theme", Some("2.0.0"), true)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_dependent_incompatible");
    assert!(e.to_string().contains("needs-base"), "{e}");
    assert_eq!(
        w.plugins
            .get(&w.admin(), "base-theme")
            .await
            .unwrap()
            .version,
        "1.0.0"
    );
}

// Dependency cycles ----------------------------------------------------

#[tokio::test]
async fn an_upgrade_that_closes_a_dependency_cycle_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let a1 = fx.release(Release::content("plugin-a", "1.0.0").repo("repo-a"));
    let a2 = fx.release(
        Release::content("plugin-a", "1.1.0")
            .repo("repo-a")
            .requires("plugin-b", "^1"),
    );
    let b = fx.release(Release::content("plugin-b", "1.0.0").requires("plugin-a", "^1"));
    signed_market(&w, &[&[&a1, &a2], &[&b]], &fx).await;
    install_version(&w, "plugin-a", Some("1.0.0"))
        .await
        .unwrap();
    install(&w, "plugin-b").await.unwrap();
    let e = upgrade(&w, "plugin-a", Some("1.1.0"), true)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_cycle", "{e}");
    assert_eq!(
        w.plugins.get(&w.admin(), "plugin-a").await.unwrap().version,
        "1.0.0"
    );
    // The plugins stay independently manageable.
    w.plugins.disable(&w.admin(), "plugin-b").await.unwrap();
}

#[tokio::test]
async fn a_plugin_that_requires_itself_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(Release::content("plugin-a", "1.0.0").requires("plugin-a", "^1"));
    signed_market(&w, &[&[&a]], &fx).await;
    let e = install(&w, "plugin-a").await.unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_cycle", "{e}");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'plugin-a'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_install_that_closes_a_cycle_through_installed_rows_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    // A row that is already installed and requires the plugin about to be installed.
    let installed = fx.release(
        Release::content("plugin-b", "1.0.0")
            .repo("repo-b")
            .requires("plugin-a", "^1"),
    );
    w.install_fixture(&installed).await;
    let a = fx.release(Release::content("plugin-a", "1.0.0").requires("plugin-b", "^1"));
    signed_market(&w, &[&[&a]], &fx).await;
    let e = install(&w, "plugin-a").await.unwrap_err();
    assert_eq!(code(&e), "plugin_dependency_cycle", "{e}");
}

// A marketplace plugin is never core ------------------------------------

#[tokio::test]
async fn a_manifest_that_declares_itself_core_is_refused_on_plan_and_install() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(Release::content("plugin-a", "1.0.0").core());
    signed_market(&w, &[&[&a]], &fx).await;
    for e in [
        plan(&w, "plugin-a", None).await.unwrap_err(),
        install(&w, "plugin-a").await.unwrap_err(),
    ] {
        assert_eq!(code(&e), "manifest_invalid", "{e}");
        assert!(e.to_string().contains("/plugin/core"), "{e}");
    }
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'plugin-a'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_third_party_manifest_with_the_foundation_flag_is_refused_with_its_own_code() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(
        Release::content("plugin-a", "1.0.0")
            .tier("native")
            .kind("module")
            .prefixes(&["ACM"])
            .foundation(),
    );
    signed_market(&w, &[&[&a]], &fx).await;
    for e in [
        plan(&w, "plugin-a", None).await.unwrap_err(),
        install(&w, "plugin-a").await.unwrap_err(),
    ] {
        assert_eq!(code(&e), "foundation_not_first_party", "{e}");
    }
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'plugin-a'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn an_upgrade_to_a_version_that_declares_itself_core_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("plugin-a", "1.0.0"));
    let v2 = fx.release(Release::content("plugin-a", "1.1.0").core());
    signed_market(&w, &[&[&v1, &v2]], &fx).await;
    install_version(&w, "plugin-a", Some("1.0.0"))
        .await
        .unwrap();
    let e = upgrade(&w, "plugin-a", Some("1.1.0"), true)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "manifest_invalid", "{e}");
    let view = w.plugins.get(&w.admin(), "plugin-a").await.unwrap();
    assert_eq!(view.version, "1.0.0");
    assert!(!view.core);
}

#[tokio::test]
async fn a_stored_manifest_with_the_core_flag_never_makes_a_marketplace_plugin_core() {
    let w = world().await;
    let fx = Fixture::new();
    // A row inserted by hand (or left by an older build) whose stored manifest says core.
    let a = fx.release(Release::content("plugin-a", "1.0.0").core());
    w.install_fixture(&a).await;
    let view = w.plugins.get(&w.admin(), "plugin-a").await.unwrap();
    assert!(!view.core, "core comes from the built-in catalog only");
    assert!(
        w.plugins
            .list(&w.admin())
            .await
            .unwrap()
            .iter()
            .all(|p| p.id != "plugin-a" || !p.core)
    );
    let off = w.plugins.disable(&w.admin(), "plugin-a").await.unwrap();
    assert_eq!(off.state, PluginState::Disabled);
}

// Collisions and tiers ---------------------------------------------------------------------------

#[tokio::test]
async fn an_installed_plugin_id_is_taken() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let digest = plan(&w, "acme-theme", None).await.unwrap().plan_digest;
    let again = install_req("acme-theme", None, Some(&digest));
    w.plugins
        .plugin_install(&w.admin(), again.clone())
        .await
        .unwrap();
    let e = w
        .plugins
        .plugin_install(&w.admin(), again)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_id_taken");
}

#[tokio::test]
async fn a_plugin_id_installed_from_another_marketplace_is_taken() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    install(&w, "acme-theme").await.unwrap();
    let other = Fixture::new();
    let o1 = other.release(Release::content("acme-theme", "1.0.0"));
    let opts = IndexOpts::signed("other-market", &other.key);
    other.publish(&opts, vec![other.entry(&[&o1])]);
    add_market(&w, &other, &opts).await;
    let e = w
        .plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: "other-market".into(),
                id: "acme-theme".into(),
                version: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_id_taken");
}

#[tokio::test]
async fn an_entity_key_prefix_of_another_plugin_is_taken() {
    let w = world().await;
    let fx = Fixture::new();
    // `N` is the key prefix of the first-party Notes module.
    let v1 = fx.release(
        Release::content("acme-mod", "1.0.0")
            .tier("native")
            .kind("module")
            .prefixes(&["N"]),
    );
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-mod", None).await.unwrap_err();
    assert_eq!(code(&e), "key_prefix_taken");
    assert!(e.to_string().contains('N'));
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.pending_build").await,
        0
    );
}

#[tokio::test]
async fn a_service_tier_plugin_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(
        Release::content("acme-conn", "1.0.0")
            .tier("service")
            .kind("connector"),
    );
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-conn", None).await.unwrap_err();
    assert_eq!(code(&e), "service_tier_unsupported");
    let e = install(&w, "acme-conn").await.unwrap_err();
    assert_eq!(code(&e), "service_tier_unsupported");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'acme-conn'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_native_plugin_records_a_pending_build_and_installs_nothing() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(
        Release::content("acme-mod", "1.0.0")
            .tier("native")
            .kind("module")
            .prefixes(&["ACM"]),
    );
    signed_market(&w, &[&[&v1]], &fx).await;
    let p = plan(&w, "acme-mod", None).await.unwrap();
    assert_eq!(p.outcome, PlanOutcome::NeedsAdminBuild);
    let out = install(&w, "acme-mod").await.unwrap();
    let InstallOutcome::NeedsAdminBuild {
        instructions,
        pending,
    } = out
    else {
        panic!("expected needs_admin_build");
    };
    assert_eq!(pending.plugin_id, "acme-mod");
    assert_eq!(
        (pending.commit.as_str(), pending.sha256.as_str()),
        (v1.commit.as_str(), v1.sha256.as_str())
    );
    let text = instructions.join("\n");
    assert!(
        text.contains(&v1.commit) && text.contains(&v1.sha256),
        "{text}"
    );
    assert!(text.contains("cargo xtask plugin-lock") && text.contains("cargo xtask plugin-wiring"));
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'acme-mod'"
        )
        .await,
        0
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin_version WHERE plugin_id = 'acme-mod'"
        )
        .await,
        0
    );
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.pending_build").await,
        1
    );
    assert!(!w.policy.store.path().join("by-hash").exists());
    assert!(
        w.audit_actions()
            .await
            .contains(&"plugins.build_requested".to_owned())
    );
    // Asking again updates the one request.
    install(&w, "acme-mod").await.unwrap();
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.pending_build").await,
        1
    );
}

#[tokio::test]
async fn a_first_party_plugin_is_managed_by_the_platform() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = w
        .plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: "first-party".into(),
                id: "notes".into(),
                version: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "first_party_managed");
    let e = upgrade(&w, "notes", None, false).await.unwrap_err();
    assert_eq!(code(&e), "first_party_managed");
    let e = w
        .plugins
        .plugin_install(&w.admin(), install_req("notes", None, None))
        .await
        .unwrap_err();
    assert!(
        matches!(code(&e), "first_party_managed" | "plugin_id_taken"),
        "{e}"
    );
}

/// The id of a plugin of ours stays ours on a server built without the plugin: only a package of
/// the plugin, which is a program of its own, may have it.
#[tokio::test]
async fn the_id_of_a_first_party_plugin_that_is_not_in_the_build_is_refused() {
    let mut w = world().await;
    let absent = ["acme-theme".to_owned(), "notes".to_owned()];
    w.catalog = w.catalog.clone().with_absent(absent);
    w.plugins = w.rebuilt();
    let fx = Fixture::new();
    let theme = fx.release(Release::content("acme-theme", "1.0.0"));
    let notes = fx.release(Release::content("notes", "1.1.0"));
    signed_market(&w, &[&[&theme], &[&notes]], &fx).await;
    // `notes` has a row in every database, `acme-theme` has none.
    for id in ["acme-theme", "notes"] {
        let e = plan(&w, id, None).await.unwrap_err();
        assert_eq!(code(&e), "first_party_managed", "{id}");
    }
}

/// CM6a D11: a first-party `connector` with `plugin.opt_in` is not installed by default and an
/// admin installs it from the build: the row is recorded `enabled`, no code is fetched, a repeat
/// is `plugin_id_taken`, a member is refused, and every other first-party plugin (and an unknown
/// id) still answers `first_party_managed`.
#[tokio::test]
async fn an_opt_in_first_party_connector_installs_enabled_from_the_build() {
    let w = world().await;
    let id = "meta-ads-connector";
    let request = |approve: Option<&str>| InstallRequest {
        marketplace: "first-party".into(),
        id: id.into(),
        version: None,
        approve: approve.map(str::to_owned),
        projects: Vec::new(),
    };
    let rows = |sql: &'static str| {
        let w = &w;
        async move { count(w, sql).await }
    };
    assert_eq!(
        rows("SELECT count(*) FROM plugins.plugin WHERE id = 'meta-ads-connector'").await,
        0,
        "not installed by default"
    );
    // A member cannot install it.
    let e = w
        .plugins
        .plugin_install(&w.member(), request(None))
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::Forbidden), "{e}");
    assert_eq!(
        rows("SELECT count(*) FROM plugins.plugin WHERE id = 'meta-ads-connector'").await,
        0
    );
    let out = w
        .plugins
        .plugin_install(&w.admin(), request(None))
        .await
        .unwrap();
    let InstallOutcome::Installed { plugin } = out else {
        panic!("an opt-in plugin installs at once: {out:?}");
    };
    assert_eq!(plugin.id, id);
    assert_eq!(plugin.state, PluginState::Enabled);
    assert_eq!(plugin.kind, "connector");
    assert_eq!(plugin.tier, "native");
    assert_eq!(plugin.marketplace, "first-party");
    assert_eq!(plugin.version, "0.1.0");
    assert!(plugin.removable);
    assert_eq!(
        rows("SELECT count(*) FROM plugins.plugin WHERE id = 'meta-ads-connector' AND state = 'enabled' AND marketplace_id = 'first-party'").await,
        1
    );
    assert_eq!(
        rows("SELECT count(*) FROM plugins.plugin_version WHERE plugin_id = 'meta-ads-connector' AND version = '0.1.0' AND length(sha256) = 64").await,
        1
    );
    assert_eq!(
        rows("SELECT count(*) FROM plugins.approval WHERE plugin_id = 'meta-ads-connector'").await,
        1
    );
    // Again: taken, nothing changes.
    let e = w
        .plugins
        .plugin_install(&w.admin(), request(None))
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_id_taken");
    // Disabled stays disabled: a repeat never re-enables.
    w.plugins.disable(&w.admin(), id).await.unwrap();
    let e = w
        .plugins
        .plugin_install(&w.admin(), request(None))
        .await
        .unwrap_err();
    assert_eq!(code(&e), "plugin_id_taken");
    // Every non-opt-in first-party plugin, and an unknown id, still refuse.
    for other in ["notes", "crm", "no-such-plugin"] {
        let e = w
            .plugins
            .plugin_install(
                &w.admin(),
                InstallRequest {
                    marketplace: "first-party".into(),
                    id: other.into(),
                    version: None,
                    approve: None,
                    projects: Vec::new(),
                },
            )
            .await
            .unwrap_err();
        assert_eq!(code(&e), "first_party_managed", "{other}");
    }
}

// Upgrade ----------------------------------------------------------------------------------------

/// base 1.0.0 with one scope and 1.1.0 with the given scopes, installed at 1.0.0.
async fn upgradable(w: &World, fx: &Fixture, new_scopes: &[&str]) -> (Released, Released) {
    let v1 =
        fx.release(Release::content("acme-theme", "1.0.0").permissions(perms(&["notes:read"])));
    let v2 = fx.release(Release::content("acme-theme", "1.1.0").permissions(perms(new_scopes)));
    signed_market(w, &[&[&v1, &v2]], fx).await;
    install_version(w, "acme-theme", Some("1.0.0"))
        .await
        .unwrap();
    (v1, v2)
}

#[tokio::test]
async fn an_upgrade_that_adds_a_scope_shows_the_diff_and_needs_approval() {
    let w = world().await;
    let fx = Fixture::new();
    upgradable(&w, &fx, &["notes:read", "tasks:read"]).await;
    let p = plan(&w, "acme-theme", None).await.unwrap();
    assert!(p.widened && p.requires_approval);
    assert_eq!(p.installed_version.as_deref(), Some("1.0.0"));
    let diff = p.permission_diff.unwrap();
    assert_eq!(diff.lists["scopes"].added, ["tasks:read"]);
    assert!(diff.lists["scopes"].removed.is_empty());
    for policy in [false, true] {
        w.policy.auto_approve.store(policy, Ordering::SeqCst);
        let e = upgrade(&w, "acme-theme", None, false).await.unwrap_err();
        assert_eq!(code(&e), "permission_review_required", "policy {policy}");
    }
    assert_eq!(
        w.plugins
            .get(&w.admin(), "acme-theme")
            .await
            .unwrap()
            .version,
        "1.0.0"
    );
}

#[tokio::test]
async fn an_upgrade_that_adds_a_data_class_needs_approval() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let v2 = fx.release(
        Release::content("acme-theme", "1.1.0")
            .permissions(json!({"data_classes": ["restricted"]})),
    );
    signed_market(&w, &[&[&v1, &v2]], &fx).await;
    install_version(&w, "acme-theme", Some("1.0.0"))
        .await
        .unwrap();
    w.policy.auto_approve.store(true, Ordering::SeqCst);
    let e = upgrade(&w, "acme-theme", None, false).await.unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
}

#[tokio::test]
async fn an_approved_upgrade_keeps_the_old_version_rows_and_files() {
    let w = world().await;
    let fx = Fixture::new();
    let (v1, v2) = upgradable(&w, &fx, &["notes:read", "tasks:read"]).await;
    let plugin = installed(upgrade(&w, "acme-theme", None, true).await.unwrap());
    assert_eq!(plugin.version, "1.1.0");
    assert_eq!(plugin.state, PluginState::Enabled);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin_version WHERE plugin_id = 'acme-theme'"
        )
        .await,
        2
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.approval WHERE plugin_id = 'acme-theme'"
        )
        .await,
        2
    );
    assert!(by_hash(&w, &v1).join("skins/theme.css").is_file());
    assert!(by_hash(&w, &v2).join("skins/theme.css").is_file());
    let actions = w.audit_actions().await;
    assert!(actions.contains(&"plugins.upgrade".to_owned()));
    assert_eq!(
        actions.iter().filter(|a| *a == "plugins.approve").count(),
        2
    );
    let d = w.audit_details("plugins.upgrade").await;
    assert_eq!(
        (d["from"].as_str(), d["to"].as_str()),
        (Some("1.0.0"), Some("1.1.0"))
    );
}

#[tokio::test]
async fn an_unwidened_upgrade_needs_approval_while_the_policy_is_off() {
    let w = world().await;
    let fx = Fixture::new();
    upgradable(&w, &fx, &["notes:read"]).await;
    let p = plan(&w, "acme-theme", None).await.unwrap();
    assert!(!p.widened && p.requires_approval);
    let e = upgrade(&w, "acme-theme", None, false).await.unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    installed(upgrade(&w, "acme-theme", None, true).await.unwrap());
}

#[tokio::test]
async fn an_unwidened_upgrade_proceeds_without_approval_when_the_policy_is_on() {
    let w = world().await;
    let fx = Fixture::new();
    upgradable(&w, &fx, &["notes:read"]).await;
    w.policy.auto_approve.store(true, Ordering::SeqCst);
    let p = plan(&w, "acme-theme", None).await.unwrap();
    assert!(!p.widened && !p.requires_approval);
    let plugin = installed(upgrade(&w, "acme-theme", None, false).await.unwrap());
    assert_eq!(plugin.version, "1.1.0");
    // Only the install was approved; the upgrade needed no approval.
    let actions = w.audit_actions().await;
    assert_eq!(
        actions.iter().filter(|a| *a == "plugins.approve").count(),
        1
    );
}

#[tokio::test]
async fn a_narrowing_upgrade_is_not_widened() {
    let w = world().await;
    let fx = Fixture::new();
    upgradable(&w, &fx, &[]).await;
    let p = plan(&w, "acme-theme", None).await.unwrap();
    assert!(!p.widened);
    assert_eq!(
        p.permission_diff.unwrap().lists["scopes"].removed,
        ["notes:read"]
    );
}

#[tokio::test]
async fn upgrading_to_the_installed_version_or_an_older_one_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let (_, _) = upgradable(&w, &fx, &["notes:read"]).await;
    installed(
        upgrade(&w, "acme-theme", Some("1.1.0"), true)
            .await
            .unwrap(),
    );
    let e = upgrade(&w, "acme-theme", Some("1.1.0"), true)
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::InvalidState(_)), "{e:?}");
    let e = upgrade(&w, "acme-theme", Some("1.0.0"), true)
        .await
        .unwrap_err();
    assert!(matches!(e, PluginsError::InvalidState(_)), "{e:?}");
}

#[tokio::test]
async fn upgrading_an_unknown_plugin_is_not_found() {
    let w = world().await;
    let e = upgrade(&w, "nothing-here", None, false).await.unwrap_err();
    assert_eq!(e, PluginsError::NotFound);
}

#[tokio::test]
async fn a_disabled_plugin_upgrades_and_stays_disabled() {
    let w = world().await;
    let fx = Fixture::new();
    upgradable(&w, &fx, &["notes:read"]).await;
    w.plugins.disable(&w.admin(), "acme-theme").await.unwrap();
    let plugin = installed(upgrade(&w, "acme-theme", None, true).await.unwrap());
    assert_eq!(
        (plugin.version.as_str(), plugin.state),
        ("1.1.0", PluginState::Disabled)
    );
}

// Immutable versions -------------------------------------------------------------------------------

#[tokio::test]
async fn a_republished_version_is_refused_and_the_stored_bytes_stay() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    let v2 = fx.release(Release::content("acme-theme", "1.1.0"));
    signed_market(&w, &[&[&v1, &v2]], &fx).await;
    install_version(&w, "acme-theme", Some("1.0.0"))
        .await
        .unwrap();
    // 1.1.0 was recorded once with other bytes (a version that was installed and went away).
    let other = "a".repeat(64);
    sqlx::query(
        "INSERT INTO plugins.plugin_version (plugin_id, version, \"commit\", sha256) \
         VALUES ('acme-theme', '1.1.0', $1, $2)",
    )
    .bind("b".repeat(40))
    .bind(&other)
    .execute(w.test.admin())
    .await
    .unwrap();
    let e = plan(&w, "acme-theme", Some("1.1.0")).await.unwrap_err();
    assert_eq!(code(&e), "version_republished");
    let e = upgrade(&w, "acme-theme", Some("1.1.0"), false)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "version_republished");
    assert_eq!(
        w.plugins
            .get(&w.admin(), "acme-theme")
            .await
            .unwrap()
            .version,
        "1.0.0"
    );
    assert!(by_hash(&w, &v1).is_dir());
    assert!(
        !by_hash(&w, &v2).exists(),
        "the republished bytes were never published"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT sha256 FROM plugins.plugin_version WHERE plugin_id = 'acme-theme' AND version = '1.1.0'"
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap(),
        other
    );
}

// Concurrency ---------------------------------------------------------------------------------------

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_concurrent_installs_of_one_plugin_let_exactly_one_win() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let p = plan(&w, "acme-theme", None).await.unwrap();
    let (c1, c2) = (w.admin(), w.admin());
    let (a, b) = tokio::join!(
        w.plugins
            .plugin_install(&c1, install_req("acme-theme", None, Some(&p.plan_digest))),
        w.plugins
            .plugin_install(&c2, install_req("acme-theme", None, Some(&p.plan_digest))),
    );
    let results = [a, b];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    let loser = results.iter().find_map(|r| r.as_ref().err()).unwrap();
    assert_eq!(code(loser), "plugin_id_taken");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'acme-theme'"
        )
        .await,
        1
    );
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin_version WHERE plugin_id = 'acme-theme'"
        )
        .await,
        1
    );
    assert!(by_hash(&w, &v1).join("skins/theme.css").is_file());
    assert_eq!(
        w.policy
            .store
            .path()
            .join("by-hash")
            .read_dir()
            .unwrap()
            .count(),
        1
    );
    let staged = w.policy.store.path().join(".staging");
    assert!(!staged.exists() || staged.read_dir().unwrap().count() == 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_install_racing_a_disable_of_its_requirement_never_both_succeed() {
    let w = world().await;
    let fx = Fixture::new();
    let b = fx.release(Release::content("base-theme", "1.0.0").repo("repo-b"));
    let d = fx.release(Release::content("needs-base", "1.0.0").requires("base-theme", "^1"));
    signed_market(&w, &[&[&b], &[&d]], &fx).await;
    install(&w, "base-theme").await.unwrap();
    let p = plan(&w, "needs-base", None).await.unwrap();
    let admin = w.admin();
    let (inst, dis) = tokio::join!(
        w.plugins.plugin_install(
            &admin,
            install_req("needs-base", None, Some(&p.plan_digest))
        ),
        w.plugins.disable(&admin, "base-theme"),
    );
    assert!(
        !(inst.is_ok() && dis.is_ok()),
        "install {inst:?} and disable {dis:?} cannot both succeed"
    );
    let base_state = w.state_of("base-theme").await;
    let dependent = count(
        &w,
        "SELECT count(*) FROM plugins.plugin WHERE id = 'needs-base'",
    )
    .await;
    // The invariant of the lifecycle holds whichever won.
    assert!(
        dependent == 0 || base_state == "enabled",
        "{dependent} {base_state}"
    );
    if let Err(e) = &inst {
        assert_eq!(code(e), "plugin_dependency_missing");
    }
    if let Err(e) = &dis {
        assert!(matches!(e, PluginsError::RequiredBy(_)), "{e:?}");
    }
}

/// An install transaction held open by hand: it has the install lock and has inserted a plugin
/// requiring `base-theme` (rows and stored manifest), but has not committed.
async fn open_install_of_dependent(w: &World) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = w.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('plugins.install'))")
        .execute(&mut *tx)
        .await
        .unwrap();
    let manifest = Release::content("needs-base", "1.0.0")
        .requires("base-theme", "^1")
        .manifest();
    sqlx::query(
        "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
         VALUES ('needs-base', 'fixture-market', 'content', 'skin', '1.0.0')",
    )
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO plugins.plugin_version (plugin_id, version, \"commit\", sha256, manifest) \
         VALUES ('needs-base', '1.0.0', 'c', 's', $1)",
    )
    .bind(manifest)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_disable_that_starts_after_an_install_took_the_lock_waits_and_then_sees_the_dependent() {
    let w = world().await;
    let fx = Fixture::new();
    let base = fx.release(Release::content("base-theme", "1.0.0").repo("repo-b"));
    w.install_fixture(&base).await;
    let tx = open_install_of_dependent(&w).await;
    let plugins = w.rebuilt();
    let cx = w.admin();
    let disable = tokio::spawn(async move { plugins.disable(&cx, "base-theme").await });
    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    assert!(
        !disable.is_finished(),
        "a lifecycle transition must wait for the install lock before it reads any row"
    );
    tx.commit().await.unwrap();
    let e = tokio::time::timeout(std::time::Duration::from_secs(20), disable)
        .await
        .expect("disable finishes once the install committed")
        .unwrap()
        .unwrap_err();
    assert!(
        matches!(e, PluginsError::RequiredBy(ref ids) if ids == &["needs-base"]),
        "{e:?}"
    );
    assert_eq!(w.state_of("base-theme").await, "enabled");
}

// Refresh versus install ----------------------------------------------

/// Runs an install of `plugin-a` that is held at the install lock while `change` edits the
/// marketplace row in the lock-holding transaction, as a refresh that committed after the install
/// planned would. Returns the install's result.
async fn install_held_at_the_lock(
    w: &World,
    plan_digest: &str,
    change: &str,
) -> Result<InstallOutcome, PluginsError> {
    let mut tx = w.test.admin().begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('plugins.install'))")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plugins = w.rebuilt();
    let (cx, digest) = (w.admin(), plan_digest.to_owned());
    let run = tokio::spawn(async move {
        plugins
            .plugin_install(&cx, install_req("plugin-a", None, Some(&digest)))
            .await
    });
    // The install has fetched, verified and published; it now waits for the lock.
    let mut waiting = false;
    for _ in 0..400 {
        let n: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(w.test.admin())
        .await
        .unwrap();
        if n > 0 {
            waiting = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    assert!(waiting, "the install never reached the install lock");
    sqlx::query(sqlx::AssertSqlSafe(change.to_owned()))
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(30), run)
        .await
        .expect("the install finishes")
        .unwrap()
}

const YANK_V1: &str = "UPDATE plugins.marketplace SET \
    index = jsonb_set(index, '{plugins,0,versions,0,yanked}', 'true'::jsonb) WHERE id = 'example-market'";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_version_yanked_by_a_refresh_after_the_plan_is_refused_at_the_lock() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(Release::content("plugin-a", "1.0.0"));
    signed_market(&w, &[&[&a]], &fx).await;
    let p = plan(&w, "plugin-a", None).await.unwrap();
    let e = install_held_at_the_lock(&w, &p.plan_digest, YANK_V1)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "version_yanked", "{e}");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'plugin-a'"
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_signer_key_set_replaced_by_a_refresh_after_the_plan_is_refused_at_the_lock() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(Release::content("plugin-a", "1.0.0"));
    signed_market(&w, &[&[&a]], &fx).await;
    let p = plan(&w, "plugin-a", None).await.unwrap();
    let e = install_held_at_the_lock(
        &w,
        &p.plan_digest,
        "UPDATE plugins.marketplace SET keys = '[]'::jsonb WHERE id = 'example-market'",
    )
    .await
    .unwrap_err();
    assert_eq!(code(&e), "marketplace_keys_changed", "{e}");
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'plugin-a'"
        )
        .await,
        0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_new_index_revision_that_changes_nothing_for_the_version_does_not_stop_the_install() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(Release::content("plugin-a", "1.0.0"));
    signed_market(&w, &[&[&a]], &fx).await;
    let p = plan(&w, "plugin-a", None).await.unwrap();
    let out = install_held_at_the_lock(
        &w,
        &p.plan_digest,
        "UPDATE plugins.marketplace SET index_commit = 'a-newer-index-revision' \
         WHERE id = 'example-market'",
    )
    .await
    .unwrap();
    assert_eq!(installed(out).id, "plugin-a");
}

// Purge --------------------------------------------------------------------------------------------

#[tokio::test]
async fn removing_and_purging_a_content_plugin_deletes_its_directory() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    install(&w, "acme-theme").await.unwrap();
    assert!(by_hash(&w, &v1).is_dir());
    let removed = w.plugins.remove(&w.admin(), "acme-theme").await.unwrap();
    assert_eq!(removed.state, PluginState::Maintenance);
    assert!(by_hash(&w, &v1).is_dir(), "the files stay until purge");
    w.plugins
        .purge(&w.admin(), "acme-theme", "acme-theme")
        .await
        .unwrap();
    assert!(!by_hash(&w, &v1).exists());
    assert_eq!(w.state_of("acme-theme").await, "purged");
}

// Authorization and refusal audit ------------------------------------------------------------------

#[tokio::test]
async fn only_an_admin_session_may_plan_install_or_upgrade() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    for cx in [w.member(), w.guest(), w.agent()] {
        assert_eq!(
            w.plugins
                .plugin_plan(&cx, plan_req("acme-theme", None))
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            w.plugins
                .plugin_install(&cx, install_req("acme-theme", None, None))
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
        assert_eq!(
            w.plugins
                .plugin_upgrade(&cx, "acme-theme", UpgradeRequest::default())
                .await
                .unwrap_err(),
            PluginsError::Forbidden
        );
    }
}

#[tokio::test]
async fn every_refusal_writes_a_refused_audit_event_with_its_code() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0").tag(Tag::Unsigned));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "tag_unsigned");
    let d = w.audit_details("plugins.refused").await;
    assert_eq!(d["code"], "tag_unsigned");
    assert_eq!(d["action"], "plan");
}

#[tokio::test]
async fn an_unknown_marketplace_or_plugin_is_not_found() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    let e = w
        .plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: "nope".into(),
                id: "acme-theme".into(),
                version: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(e, PluginsError::NotFound);
    assert_eq!(
        plan(&w, "nope", None).await.unwrap_err(),
        PluginsError::NotFound
    );
}

#[tokio::test]
async fn a_local_plugin_repository_is_refused_when_local_sources_are_off() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(Release::content("acme-theme", "1.0.0"));
    signed_market(&w, &[&[&v1]], &fx).await;
    w.policy.allow_local.store(false, Ordering::SeqCst);
    let e = plan(&w, "acme-theme", None).await.unwrap_err();
    assert_eq!(code(&e), "source_not_allowed");
}

// Display names, build steps, pending builds and the remove pre-check (PL3b-3) ----------------------

fn native(id: &str, version: &str) -> Release {
    Release::content(id, version)
        .tier("native")
        .kind("module")
        .prefixes(&["ACM"])
}

async fn pending(w: &World, market: &str) -> Vec<wrapt_plugins_api::PendingBuildItem> {
    w.plugins
        .marketplace_pending_builds(&w.admin(), market)
        .await
        .unwrap()
}

async fn usage(w: &World, market: &str) -> wrapt_plugins_api::MarketplaceUsage {
    w.plugins
        .marketplace_usage(&w.admin(), market)
        .await
        .unwrap()
}

#[tokio::test]
async fn catalog_plugins_and_dependencies_carry_a_display_name() {
    let w = world().await;
    let fx = Fixture::new();
    let base = fx.release(Release::content("base-theme", "1.0.0"));
    let top = fx.release(
        Release::content("skin-pack", "1.0.0")
            .repo("skin")
            .requires("base-theme", "^1")
            .requires("ghost-plugin", "^1"),
    );
    signed_market(&w, &[&[&base], &[&top]], &fx).await;
    // Not installed: the id humanized.
    let list = w
        .plugins
        .marketplace_plugins(&w.admin(), MARKET)
        .await
        .unwrap()
        .items;
    let names: Vec<(&str, &str)> = list
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    assert_eq!(
        names,
        vec![("base-theme", "Base Theme"), ("skin-pack", "Skin Pack")]
    );
    // Installed: the manifest name.
    installed(install(&w, "base-theme").await.unwrap());
    let list = w
        .plugins
        .marketplace_plugins(&w.admin(), MARKET)
        .await
        .unwrap()
        .items;
    assert_eq!(list[0].name, "Plugin base-theme");
    assert_eq!(list[1].name, "Skin Pack");
    // The plan names installed and missing dependencies the same way.
    let p = plan(&w, "skin-pack", None).await.unwrap();
    let deps: Vec<(&str, &str)> = p
        .dependencies
        .iter()
        .map(|d| (d.id.as_str(), d.name.as_str()))
        .collect();
    assert_eq!(
        deps,
        vec![
            ("base-theme", "Plugin base-theme"),
            ("ghost-plugin", "Ghost Plugin")
        ]
    );
    // A preview names the same way.
    let q = w
        .plugins
        .marketplace_preview(
            &w.admin(),
            wrapt_plugins_api::MarketplaceSource {
                url: fx.market_url(),
                ref_name: None,
                subdir: None,
            },
        )
        .await
        .unwrap();
    assert_eq!(q.plugins[0].name, "Plugin base-theme");
}

#[tokio::test]
async fn a_plan_lists_build_steps_for_native_plugins_only_and_the_digest_ignores_them() {
    let w = world().await;
    let fx = Fixture::new();
    let n = fx.release(native("acme-mod", "1.0.0"));
    let c = fx.release(Release::content("acme-theme", "1.0.0").repo("theme"));
    signed_market(&w, &[&[&n], &[&c]], &fx).await;
    let content = plan(&w, "acme-theme", None).await.unwrap();
    assert!(content.build_steps.is_empty());
    let p = plan(&w, "acme-mod", None).await.unwrap();
    assert_eq!(p.outcome, PlanOutcome::NeedsAdminBuild);
    assert!(!p.build_steps.is_empty());
    let InstallOutcome::NeedsAdminBuild { instructions, .. } =
        install(&w, "acme-mod").await.unwrap()
    else {
        panic!("expected needs_admin_build");
    };
    assert_eq!(p.build_steps, instructions);
    // The digest the admin approves is the same as before build_steps existed.
    let mut stripped = p.clone();
    stripped.build_steps.clear();
    assert_eq!(stripped.plan_digest, p.plan_digest);
    assert_eq!(
        plan(&w, "acme-mod", None).await.unwrap().plan_digest,
        p.plan_digest
    );
}

#[tokio::test]
async fn pending_builds_list_the_requests_of_one_marketplace_newest_first() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(native("acme-mod", "1.0.0"));
    let v2 = fx.release(native("acme-mod", "1.1.0"));
    signed_market(&w, &[&[&v1, &v2]], &fx).await;
    assert!(pending(&w, MARKET).await.is_empty());
    let InstallOutcome::NeedsAdminBuild { instructions, .. } =
        install_version(&w, "acme-mod", Some("1.0.0"))
            .await
            .unwrap()
    else {
        panic!("expected needs_admin_build");
    };
    let items = pending(&w, MARKET).await;
    assert_eq!(items.len(), 1);
    let it = &items[0];
    assert_eq!(
        (it.plugin_id.as_str(), it.name.as_str(), it.version.as_str()),
        ("acme-mod", "Plugin acme-mod", "1.0.0")
    );
    assert_eq!(it.marketplace, MARKET);
    assert_eq!(
        (it.commit.as_str(), it.sha256.as_str()),
        (v1.commit.as_str(), v1.sha256.as_str())
    );
    assert_eq!(it.instructions, instructions);
    install_version(&w, "acme-mod", Some("1.1.0"))
        .await
        .unwrap();
    let items = pending(&w, MARKET).await;
    let versions: Vec<&str> = items.iter().map(|i| i.version.as_str()).collect();
    assert_eq!(versions, vec!["1.1.0", "1.0.0"]);
    // Another marketplace has none; an unknown one is not found.
    let other = Fixture::new();
    let o = other.release(Release::content("other-theme", "1.0.0"));
    let opts = IndexOpts::signed("other-market", &other.key);
    other.publish(&opts, vec![other.entry(&[&o])]);
    w.plugins
        .marketplace_add(
            &w.admin(),
            AddMarketplace {
                url: other.market_url(),
                ref_name: None,
                subdir: None,
                approved_fingerprints: vec![other.key.fingerprint.clone()],
                accept_unsigned: false,
            },
        )
        .await
        .unwrap();
    assert!(pending(&w, "other-market").await.is_empty());
    assert_eq!(
        w.plugins
            .marketplace_pending_builds(&w.admin(), "nope")
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
}

#[tokio::test]
async fn pending_build_instructions_survive_an_index_that_drops_the_entry() {
    let w = world().await;
    let fx = Fixture::new();
    let m = fx.release(
        native("mono-mod", "1.0.0")
            .subdir("plugins/mono-mod")
            .tag(Tag::None),
    );
    let c = fx.release(Release::content("acme-theme", "1.0.0").repo("theme"));
    let opts = IndexOpts::unsigned(MARKET);
    fx.publish(&opts, vec![fx.entry(&[&m]), fx.entry(&[&c])]);
    add_market(&w, &fx, &opts).await;
    let InstallOutcome::NeedsAdminBuild { instructions, .. } =
        install(&w, "mono-mod").await.unwrap()
    else {
        panic!("expected needs_admin_build");
    };
    assert!(
        instructions.join("\n").contains("plugins/mono-mod"),
        "{instructions:?}"
    );
    // The index is refreshed without the entry: the stored steps stay.
    fx.publish(&opts, vec![fx.entry(&[&c])]);
    refresh(&w, MARKET).await;
    let items = pending(&w, MARKET).await;
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].instructions, instructions);
}

#[tokio::test]
async fn a_pending_build_without_stored_instructions_falls_back_to_the_index_entry() {
    let w = world().await;
    let fx = Fixture::new();
    let m = fx.release(
        native("mono-mod", "1.0.0")
            .subdir("plugins/mono-mod")
            .tag(Tag::None),
    );
    let c = fx.release(Release::content("acme-theme", "1.0.0").repo("theme"));
    let opts = IndexOpts::unsigned(MARKET);
    fx.publish(&opts, vec![fx.entry(&[&m]), fx.entry(&[&c])]);
    add_market(&w, &fx, &opts).await;
    let InstallOutcome::NeedsAdminBuild { instructions, .. } =
        install(&w, "mono-mod").await.unwrap()
    else {
        panic!("expected needs_admin_build");
    };
    // A row recorded before the column existed.
    sqlx::raw_sql("UPDATE plugins.pending_build SET instructions = NULL")
        .execute(w.test.admin())
        .await
        .unwrap();
    assert_eq!(pending(&w, MARKET).await[0].instructions, instructions);
    // The entry is gone: no steps, the item stays.
    fx.publish(&opts, vec![fx.entry(&[&c])]);
    refresh(&w, MARKET).await;
    let items = pending(&w, MARKET).await;
    assert_eq!(items.len(), 1);
    assert!(items[0].instructions.is_empty());
}

#[tokio::test]
async fn only_an_admin_session_reads_pending_builds_and_usage() {
    let w = world().await;
    let fx = Fixture::new();
    let c = fx.release(Release::content("acme-theme", "1.0.0").repo("theme"));
    signed_market(&w, &[&[&c]], &fx).await;
    for cx in [w.member(), w.guest(), w.agent()] {
        let e = w
            .plugins
            .marketplace_pending_builds(&cx, MARKET)
            .await
            .unwrap_err();
        assert_eq!(e, PluginsError::Forbidden);
        let e = w.plugins.marketplace_usage(&cx, MARKET).await.unwrap_err();
        assert_eq!(e, PluginsError::Forbidden);
    }
    assert_eq!(
        w.plugins
            .marketplace_usage(&w.admin(), "nope")
            .await
            .unwrap_err(),
        PluginsError::NotFound
    );
}

#[tokio::test]
async fn usage_follows_the_remove_lifecycle_until_the_plugin_is_purged() {
    let w = world().await;
    let fx = Fixture::new();
    let c = fx.release(Release::content("acme-theme", "1.0.0").repo("theme"));
    let n = fx.release(native("acme-mod", "1.0.0"));
    signed_market(&w, &[&[&c], &[&n]], &fx).await;
    let u = usage(&w, MARKET).await;
    assert!(!u.first_party && u.plugins.is_empty() && u.removable);
    assert_eq!(u.pending_builds, 0);

    installed(install(&w, "acme-theme").await.unwrap());
    install(&w, "acme-mod").await.unwrap();
    let u = usage(&w, MARKET).await;
    assert!(!u.removable);
    assert_eq!(u.pending_builds, 1);
    assert_eq!(u.plugins.len(), 1);
    assert_eq!(
        (u.plugins[0].plugin_id.as_str(), u.plugins[0].name.as_str()),
        ("acme-theme", "Plugin acme-theme")
    );
    assert_eq!(
        (u.plugins[0].version.as_str(), u.plugins[0].state),
        ("1.0.0", PluginState::Enabled)
    );
    // Disabled blocks.
    w.plugins.disable(&w.admin(), "acme-theme").await.unwrap();
    let u = usage(&w, MARKET).await;
    assert!(!u.removable);
    assert_eq!(u.plugins[0].state, PluginState::Disabled);
    w.plugins.enable(&w.admin(), "acme-theme").await.unwrap();
    // Removed (maintenance) still blocks, and :remove agrees.
    w.plugins.remove(&w.admin(), "acme-theme").await.unwrap();
    let u = usage(&w, MARKET).await;
    assert!(!u.removable);
    assert_eq!(u.plugins[0].state, PluginState::Maintenance);
    let e = w
        .plugins
        .marketplace_remove(&w.admin(), MARKET)
        .await
        .unwrap_err();
    assert_eq!(code(&e), "marketplace_in_use");
    // Purged stops blocking; the pending build is still counted.
    w.plugins
        .purge(&w.admin(), "acme-theme", "acme-theme")
        .await
        .unwrap();
    let u = usage(&w, MARKET).await;
    assert!(u.plugins.is_empty() && u.removable);
    assert_eq!(u.pending_builds, 1);
    w.plugins
        .marketplace_remove(&w.admin(), MARKET)
        .await
        .unwrap();
}

#[tokio::test]
async fn usage_of_the_first_party_marketplace_is_not_removable() {
    let w = world().await;
    let u = usage(&w, "first-party").await;
    assert!(u.first_party && !u.removable);
}
