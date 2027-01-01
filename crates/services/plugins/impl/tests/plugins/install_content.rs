//! The content tier of the install flow and the content registry (PL6 T3): validation before
//! publish, the permission review of what content brings, the registry and its sinks. Local git
//! fixtures and a real database; needs `WRAPT_TEST_DATABASE_URL`, `git` and `ssh-keygen`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};
use support::market::{Fixture, IndexOpts, Release, Released};
use support::{FakeValidator, RecordingSink, World};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_plugins_api::{
    AddMarketplace, ContentBundle, ContentFilter, ContentRegistry, InstallOutcome, InstallPlan,
    InstallRequest, MarketplacesService, PlanRequest, PluginInstallService, PluginState,
    PluginsError, PluginsService, UpgradeRequest,
};

const MARKET: &str = "example-market";
const SKILL: &str = "---\nname: review\ndescription: Review a change.\n---\n\nRead it.\n";

fn code(e: &PluginsError) -> &'static str {
    e.module_code().unwrap_or("none")
}

async fn world() -> World {
    let w = World::new().await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

async fn world_with(sink: &Arc<RecordingSink>, validator: bool) -> World {
    let v: Option<Arc<dyn wrapt_plugins_api::TemplateValidator>> =
        validator.then(|| Arc::new(FakeValidator) as _);
    let w = World::with(v, vec![sink.clone()]).await;
    w.policy.allow_local.store(true, Ordering::SeqCst);
    w
}

async fn market(w: &World, plugins: &[&[&Released]], fx: &Fixture) {
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, plugins.iter().map(|p| fx.entry(p)).collect());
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

async fn plan(w: &World, id: &str, version: Option<&str>) -> Result<InstallPlan, PluginsError> {
    w.plugins
        .plugin_plan(
            &w.admin(),
            PlanRequest {
                marketplace: MARKET.into(),
                id: id.into(),
                version: version.map(str::to_owned),
            },
        )
        .await
}

async fn install(w: &World, id: &str) -> Result<InstallOutcome, PluginsError> {
    let p = plan(w, id, None).await?;
    w.plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: id.into(),
                version: None,
                approve: Some(p.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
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

fn dirs_in_store(w: &World) -> usize {
    let base = w.policy.store.path().join("by-hash");
    base.read_dir().map_or(0, Iterator::count)
}

fn staging_is_empty(w: &World) -> bool {
    let staged = w.policy.store.path().join(".staging");
    !staged.exists() || staged.read_dir().unwrap().count() == 0
}

async fn bundles(w: &World) -> Vec<ContentBundle> {
    w.plugins
        .bundles(&w.admin(), &ContentFilter::default())
        .await
        .unwrap()
}

fn empty_content() -> Value {
    json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []})
}

fn harness(id: &str, version: &str, block: Value) -> Release {
    Release::content(id, version)
        .kind("harness")
        .content_block(empty_content())
        .harness_block(block)
}

fn skin(id: &str, version: &str) -> Release {
    Release::content(id, version).file("skins/theme.css", "--accent: #3366ff;\n")
}

// Kinds ----------------------------------------------------------------------------------------

#[tokio::test]
async fn each_kind_installs_and_appears_in_the_registry() {
    let w = world().await;
    let fx = Fixture::new();
    let h = fx.release(
        harness(
            "acme-harness",
            "1.0.0",
            json!({
                "credentials": [{"id": "acme", "label": "Acme key", "kind": "api_key", "level": "person", "env": {"ACME_API_TOKEN": "token"}}],
                "egress": [{"host": "api.acme.example"}],
                "hooks": [{"event": "Stop", "command": "acme-hook stop"}],
            }),
        )
        .repo("r-harness"),
    );
    let s = fx.release(
        Release::content("acme-skills", "1.0.0")
            .kind("skill-pack")
            .content_block(json!({"skills": ["skills/*"], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []}))
            .file("skills/review/SKILL.md", SKILL)
            .repo("r-skills"),
    );
    let t = fx.release(
        Release::content("acme-templates", "1.0.0")
            .kind("template-pack")
            .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": ["templates/**/*"], "tokens": []}))
            .file("templates/notes/meeting.json", "{\"title\": \"Meeting\"}\n")
            .repo("r-templates"),
    );
    let k = fx.release(skin("acme-skin", "1.0.0").repo("r-skin"));
    market(&w, &[&[&h], &[&s], &[&t], &[&k]], &fx).await;
    for id in ["acme-harness", "acme-skills", "acme-templates", "acme-skin"] {
        install(&w, id).await.unwrap();
    }
    let all = bundles(&w).await;
    assert_eq!(all.len(), 4);
    let by = |id: &str| all.iter().find(|b| b.plugin_id == id).unwrap();
    assert_eq!(by("acme-harness").kind, "harness");
    assert_eq!(by("acme-harness").sha256, h.sha256);
    assert_eq!(by("acme-harness").version, "1.0.0");
    assert!(!by("acme-harness").shadowed);
    assert_eq!(by("acme-harness").pieces.hooks[0].command, "acme-hook stop");
    // The credential names no provider, so nothing satisfies it.
    assert_eq!(by("acme-harness").unmet[0].id, "acme");
    let skill = &by("acme-skills").pieces.skills[0];
    assert_eq!(skill.name, "review");
    assert_eq!(skill.files[0].path, "SKILL.md");
    assert_eq!(skill.digest.len(), 64);
    assert_eq!(
        by("acme-templates").pieces.templates[0].path,
        "templates/notes/meeting.json"
    );
    assert_eq!(
        by("acme-skin").pieces.tokens[0].declarations[0].name,
        "--accent"
    );
    assert!(by("acme-skin").pieces.skills.is_empty());
    // The filter and the single lookup.
    let only = w
        .plugins
        .bundles(
            &w.admin(),
            &ContentFilter {
                kind: Some("skin".into()),
                include_shadowed: false,
            },
        )
        .await
        .unwrap();
    assert_eq!(only.len(), 1);
    let one = w
        .plugins
        .bundle(&w.admin(), "acme-skills")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(one.plugin_id, "acme-skills");
    assert!(
        w.plugins
            .bundle(&w.admin(), "ghost")
            .await
            .unwrap()
            .is_none()
    );
    // The admin view.
    let view = w.plugins.content(&w.admin(), "acme-skin").await.unwrap();
    assert_eq!(view.state, PluginState::Enabled);
}

// Refusals -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_bad_file_is_refused_and_nothing_is_left() {
    let w = world().await;
    let fx = Fixture::new();
    let bad = fx.release(
        Release::content("bad-skills", "1.0.0")
            .kind("skill-pack")
            .content_block(json!({"skills": ["skills/*"], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": [], "tokens": []}))
            .file("skills/review/SKILL.md", "---\nname: review\n---\nno description\n")
            .repo("r-bad"),
    );
    let hook = fx.release(
        Release::content("bad-hooks", "1.0.0")
            .kind("harness")
            .content_block(json!({"skills": [], "agent_config": [], "hooks": ["hooks/*"], "mcp_servers": [], "templates": [], "tokens": []}))
            .file("hooks/a.json", "{\"hooks\": [{\"event\": \"Nope\", \"command\": \"x\"}]}\n")
            .repo("r-hook"),
    );
    market(&w, &[&[&bad], &[&hook]], &fx).await;
    let e = install(&w, "bad-skills").await.unwrap_err();
    assert_eq!(code(&e), "content_invalid");
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    let e = install(&w, "bad-hooks").await.unwrap_err();
    assert_eq!(code(&e), "harness_command_not_allowed");
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    for table in [
        "SELECT count(*) FROM plugins.plugin WHERE id LIKE 'bad-%'",
        "SELECT count(*) FROM plugins.plugin_version WHERE plugin_id LIKE 'bad-%'",
        "SELECT count(*) FROM plugins.approval WHERE plugin_id LIKE 'bad-%'",
    ] {
        assert_eq!(count(&w, table).await, 0, "{table}");
    }
    assert!(!by_hash(&w, &bad).exists());
    assert!(!by_hash(&w, &hook).exists());
    assert_eq!(dirs_in_store(&w), 0);
    assert!(staging_is_empty(&w));
}

#[tokio::test]
async fn a_reserved_harness_id_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let r = fx.release(harness("wrapt", "1.0.0", json!({"hooks": []})).repo("r-wrapt"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&r])]);
    let added = w
        .plugins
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
        .await;
    let refused = match added {
        Err(e) => Some(e),
        Ok(_) => install(&w, "wrapt").await.err(),
    };
    assert!(refused.is_some(), "the reserved id was installed");
    assert_eq!(
        count(&w, "SELECT count(*) FROM plugins.plugin WHERE id = 'wrapt'").await,
        0
    );
    assert_eq!(dirs_in_store(&w), 0);
}

#[tokio::test]
async fn loop_templates_need_the_validator_and_must_pass_it() {
    let tpl = |id: &str, body: &str, repo: &str, fx: &Fixture| {
        fx.release(
            Release::content(id, "1.0.0")
                .kind("template-pack")
                .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": ["templates/**/*"], "tokens": []}))
                .file("templates/loops/triage.toml", body)
                .repo(repo),
        )
    };
    // No validator in the service: refused, typed 503, nothing left.
    let sink = Arc::new(RecordingSink::default());
    let w = world_with(&sink, false).await;
    let fx = Fixture::new();
    let ok = tpl(
        "loops-ok",
        "id = \"triage\"\ntitle = \"Triage\"\n",
        "r-ok",
        &fx,
    );
    market(&w, &[&[&ok]], &fx).await;
    let e = install(&w, "loops-ok").await.unwrap_err();
    assert_eq!(code(&e), "validator_unavailable");
    assert_eq!(e.error_code(), ErrorCode::ServiceUnavailable);
    assert_eq!(dirs_in_store(&w), 0);
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'loops-ok'"
        )
        .await,
        0
    );

    // With the validator: a valid template installs, an invalid one is content_invalid.
    let sink = Arc::new(RecordingSink::default());
    let w = world_with(&sink, true).await;
    let fx = Fixture::new();
    let ok = tpl(
        "loops-ok",
        "id = \"triage\"\ntitle = \"Triage\"\n",
        "r-ok",
        &fx,
    );
    let bad = tpl(
        "loops-bad",
        "id = \"triage\"\ntitle = \"INVALID\"\n",
        "r-bad",
        &fx,
    );
    market(&w, &[&[&ok], &[&bad]], &fx).await;
    install(&w, "loops-ok").await.unwrap();
    assert_eq!(bundles(&w).await[0].pieces.loop_templates.len(), 1);
    let e = install(&w, "loops-bad").await.unwrap_err();
    assert_eq!(code(&e), "content_invalid");
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    assert!(!by_hash(&w, &bad).exists());
    assert_eq!(
        count(
            &w,
            "SELECT count(*) FROM plugins.plugin WHERE id = 'loops-bad'"
        )
        .await,
        0
    );
    assert!(staging_is_empty(&w));
}

#[tokio::test]
async fn duplicate_loop_template_ids_are_refused_and_an_upgrade_keeps_the_old_install() {
    let sink = Arc::new(RecordingSink::default());
    let w = world_with(&sink, true).await;
    let fx = Fixture::new();
    let pack = |version: &str, files: &[(&str, &str)]| {
        let mut r = Release::content("loops-pack", version)
            .kind("template-pack")
            .content_block(json!({"skills": [], "agent_config": [], "hooks": [], "mcp_servers": [], "templates": ["templates/**/*"], "tokens": []}))
            .repo("r-loops");
        for (path, id) in files {
            r = r.file(path, &format!("id = \"{id}\"\ntitle = \"T\"\n"));
        }
        fx.release(r)
    };
    let v1 = pack(
        "1.0.0",
        &[
            ("templates/loops/a.toml", "alpha"),
            ("templates/loops/b.toml", "beta"),
        ],
    );
    let v2 = pack(
        "1.1.0",
        &[
            ("templates/loops/a.toml", "alpha"),
            ("templates/loops/b.toml", "alpha"),
        ],
    );
    market(&w, &[&[&v1, &v2]], &fx).await;
    let first = plan(&w, "loops-pack", Some("1.0.0")).await.unwrap();
    w.plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: "loops-pack".into(),
                version: Some("1.0.0".into()),
                approve: Some(first.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
    let told = sink.calls.lock().unwrap().len();
    assert_eq!(bundles(&w).await[0].pieces.loop_templates.len(), 2);

    let p = plan(&w, "loops-pack", Some("1.1.0")).await;
    let e = match p {
        Err(e) => e,
        Ok(p) => w
            .plugins
            .plugin_upgrade(
                &w.admin(),
                "loops-pack",
                UpgradeRequest {
                    version: Some("1.1.0".into()),
                    approve: Some(p.plan_digest),
                },
            )
            .await
            .unwrap_err(),
    };
    assert_eq!(code(&e), "content_invalid");
    assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    // The old installation and what it registered are intact.
    let b = bundles(&w).await;
    assert_eq!(b[0].version, "1.0.0");
    assert_eq!(b[0].pieces.loop_templates.len(), 2);
    assert_eq!(sink.calls.lock().unwrap().len(), told);
    assert!(!by_hash(&w, &v2).exists());
    assert!(staging_is_empty(&w));
}

#[tokio::test]
async fn a_manifest_level_harness_failure_keeps_its_own_code() {
    let w = world().await;
    let fx = Fixture::new();
    let dup = fx.release(
        harness(
            "dup-harness",
            "1.0.0",
            json!({"onboarding": [
                {"id": "intro", "title": "One", "description": "d", "kind": "self_report"},
                {"id": "intro", "title": "Two", "description": "d", "kind": "self_report"}
            ]}),
        )
        .repo("r-dup"),
    );
    let ev = fx.release(
        harness(
            "event-harness",
            "1.0.0",
            json!({"hooks": [{"event": "Nonsense", "command": "acme-hook run"}]}),
        )
        .repo("r-event"),
    );
    market(&w, &[&[&dup], &[&ev]], &fx).await;
    for (id, want) in [
        ("dup-harness", "harness_duplicate_id"),
        ("event-harness", "harness_command_not_allowed"),
    ] {
        let e = plan(&w, id, None).await.unwrap_err();
        assert_eq!(code(&e), want, "{id}: {e:?}");
        assert_eq!(e.error_code(), ErrorCode::ValidationFailed);
    }
    assert_eq!(dirs_in_store(&w), 0);
}

// Lifecycle ------------------------------------------------------------------------------------

#[tokio::test]
async fn remove_then_purge_drops_the_registry_answers_and_the_files() {
    let sink = Arc::new(RecordingSink::default());
    let w = world_with(&sink, false).await;
    let fx = Fixture::new();
    let k = fx.release(skin("acme-skin", "1.0.0"));
    market(&w, &[&[&k]], &fx).await;
    install(&w, "acme-skin").await.unwrap();
    assert_eq!(bundles(&w).await.len(), 1);
    let cx = w.admin();

    w.plugins.disable(&cx, "acme-skin").await.unwrap();
    assert!(bundles(&w).await.is_empty());
    assert!(w.plugins.bundle(&cx, "acme-skin").await.unwrap().is_none());
    w.plugins.enable(&cx, "acme-skin").await.unwrap();
    assert_eq!(bundles(&w).await.len(), 1);

    w.plugins.remove(&cx, "acme-skin").await.unwrap();
    assert!(bundles(&w).await.is_empty());
    assert!(by_hash(&w, &k).is_dir(), "remove keeps the files");
    w.plugins
        .purge(&cx, "acme-skin", "acme-skin")
        .await
        .unwrap();
    assert!(bundles(&w).await.is_empty());
    assert!(
        !by_hash(&w, &k).exists(),
        "purge deletes the unreferenced files"
    );
    let e = w.plugins.content(&cx, "acme-skin").await.unwrap_err();
    assert_eq!(e, PluginsError::NotFound);

    // Install, enable, disable, remove, purge each told the sink; the last told it `None`.
    let calls = sink.calls.lock().unwrap();
    let seen: Vec<bool> = calls.iter().map(|(_, b)| b.is_some()).collect();
    assert_eq!(seen, [true, false, true, false, false]);
    assert!(calls.iter().all(|(id, _)| id == "acme-skin"));
}

#[tokio::test]
async fn the_registry_has_no_state_in_memory() {
    let w = world().await;
    let fx = Fixture::new();
    let k = fx.release(skin("acme-skin", "1.0.0"));
    market(&w, &[&[&k]], &fx).await;
    install(&w, "acme-skin").await.unwrap();
    let again = w.rebuilt();
    let got = again
        .bundles(&w.admin(), &ContentFilter::default())
        .await
        .unwrap();
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].sha256, k.sha256);
    // A state change through one service shows in the other at once.
    w.plugins.disable(&w.admin(), "acme-skin").await.unwrap();
    assert!(
        again
            .bundles(&w.admin(), &ContentFilter::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_same_bytes_are_the_same_directory_and_a_republish_is_refused() {
    let w = world().await;
    let fx = Fixture::new();
    let k = fx.release(skin("acme-skin", "1.0.0"));
    market(&w, &[&[&k]], &fx).await;
    install(&w, "acme-skin").await.unwrap();
    let dir = by_hash(&w, &k);
    assert!(dir.is_dir());
    // Planning again publishes the same bytes to the same directory (nothing new appears).
    plan(&w, "acme-skin", Some("1.0.0")).await.unwrap_err(); // installed already
    assert_eq!(dirs_in_store(&w), 1);
    // The version was recorded once with other bytes: refused, and its bytes never appear.
    sqlx::query(
        "INSERT INTO plugins.plugin_version (plugin_id, version, \"commit\", sha256) \
         VALUES ('acme-skin', '1.1.0', $1, $2)",
    )
    .bind("b".repeat(40))
    .bind("a".repeat(64))
    .execute(w.test.admin())
    .await
    .unwrap();
    let v2 = fx.release(skin("acme-skin", "1.1.0").file("skins/extra.css", "--b: #000;\n"));
    let opts = IndexOpts::signed(MARKET, &fx.key);
    fx.publish(&opts, vec![fx.entry(&[&k, &v2])]);
    // The marketplace refresh already refuses the republished version.
    let e = w
        .plugins
        .marketplace_refresh(
            &w.admin(),
            MARKET,
            wrapt_plugins_api::RefreshMarketplace::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "version_republished");
    assert!(!by_hash(&w, &v2).exists());
    assert_eq!(dirs_in_store(&w), 1);
    assert!(staging_is_empty(&w));
}

// Permissions ----------------------------------------------------------------------------------

#[tokio::test]
async fn a_file_only_hook_in_an_upgrade_widens_and_needs_approval_even_under_auto_approve() {
    let w = world().await;
    w.policy.auto_approve.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    let v1 = fx.release(harness(
        "acme-harness",
        "1.0.0",
        json!({"egress": [{"host": "api.acme.example"}]}),
    ));
    let v2 = fx.release(
        Release::content("acme-harness", "1.1.0")
            .kind("harness")
            .content_block(json!({"skills": [], "agent_config": [], "hooks": ["hooks/*"], "mcp_servers": [], "templates": [], "tokens": []}))
            .harness_block(json!({"egress": [{"host": "api.acme.example"}]}))
            .file("hooks/more.json", "{\"hooks\": [{\"event\": \"Stop\", \"command\": \"acme-hook stop\"}]}\n"),
    );
    market(&w, &[&[&v1, &v2]], &fx).await;
    // v1 installs; its egress host and nothing else is what it brings.
    let first = plan(&w, "acme-harness", Some("1.0.0")).await.unwrap();
    assert!(
        first.permissions["egress"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h == "api.acme.example")
    );
    w.plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: "acme-harness".into(),
                version: Some("1.0.0".into()),
                approve: Some(first.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
    let p = plan(&w, "acme-harness", Some("1.1.0")).await.unwrap();
    assert!(p.widened, "{:?}", p.permission_diff);
    assert!(p.requires_approval);
    let added = &p.permission_diff.as_ref().unwrap().lists["commands"].added;
    assert_eq!(added, &["hook: Stop: acme-hook stop"]);
    let e = w
        .plugins
        .plugin_upgrade(&w.admin(), "acme-harness", UpgradeRequest::default())
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
    w.plugins
        .plugin_upgrade(
            &w.admin(),
            "acme-harness",
            UpgradeRequest {
                version: None,
                approve: Some(p.plan_digest),
            },
        )
        .await
        .unwrap();
    assert_eq!(bundles(&w).await[0].version, "1.1.0");
    assert_eq!(bundles(&w).await[0].pieces.hooks.len(), 1);
}

fn credential_block(provider: &str, level: &str) -> Value {
    json!({"credentials": [{
        "id": "acme", "label": "Acme key", "kind": "api_key", "level": level,
        "env": {"ACME_API_TOKEN": "token"}, "provider": provider
    }]})
}

#[tokio::test]
async fn the_review_records_the_credential_source_and_level_and_a_change_of_either_widens() {
    let w = world().await;
    w.policy.auto_approve.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    let v1 = fx.release(harness(
        "acme-harness",
        "1.0.0",
        credential_block("acme", "person"),
    ));
    // The same id, a different provider.
    let v2 = fx.release(harness(
        "acme-harness",
        "1.1.0",
        credential_block("other", "person"),
    ));
    // The same id and provider, a different level.
    let v3 = fx.release(harness(
        "acme-harness",
        "1.2.0",
        credential_block("acme", "organisation"),
    ));
    // Nothing changed: only the version.
    let v4 = fx.release(harness(
        "acme-harness",
        "1.3.0",
        credential_block("acme", "person"),
    ));
    market(&w, &[&[&v1, &v2, &v3, &v4]], &fx).await;
    let first = plan(&w, "acme-harness", Some("1.0.0")).await.unwrap();
    assert_eq!(
        first.permissions["secrets"],
        json!(["acme:acme:person:api_key"])
    );
    w.plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: "acme-harness".into(),
                version: Some("1.0.0".into()),
                approve: Some(first.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
    for (version, added) in [
        ("1.1.0", "acme:other:person:api_key"),
        ("1.2.0", "acme:acme:organisation:api_key"),
    ] {
        let p = plan(&w, "acme-harness", Some(version)).await.unwrap();
        assert!(p.widened, "{version}: {:?}", p.permission_diff);
        assert!(p.requires_approval);
        assert_eq!(
            p.permission_diff.as_ref().unwrap().lists["secrets"].added,
            [added]
        );
    }
    // Under auto-approve an upgrade that changes nothing about its credentials is not widened.
    let p = plan(&w, "acme-harness", Some("1.3.0")).await.unwrap();
    assert!(!p.widened, "{:?}", p.permission_diff);
    assert!(!p.requires_approval);
    let e = w
        .plugins
        .plugin_upgrade(
            &w.admin(),
            "acme-harness",
            UpgradeRequest {
                version: Some("1.1.0".into()),
                approve: None,
            },
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
}

#[tokio::test]
async fn a_newline_in_a_hook_command_widens_an_upgrade_even_under_auto_approve() {
    let w = world().await;
    w.policy.auto_approve.store(true, Ordering::SeqCst);
    let fx = Fixture::new();
    let hooks_block = json!({"skills": [], "agent_config": [], "hooks": ["hooks/*"], "mcp_servers": [], "templates": [], "tokens": []});
    let v1 = fx.release(
        Release::content("acme-harness", "1.0.0")
            .kind("harness")
            .content_block(hooks_block.clone())
            .harness_block(json!({}))
            .file(
                "hooks/more.json",
                "{\"hooks\": [{\"event\": \"Stop\", \"command\": \"true # note printf x\"}]}\n",
            ),
    );
    let v2 = fx.release(
        Release::content("acme-harness", "1.1.0")
            .kind("harness")
            .content_block(hooks_block)
            .harness_block(json!({}))
            .file(
                "hooks/more.json",
                "{\"hooks\": [{\"event\": \"Stop\", \"command\": \"true # note\\nprintf x\"}]}\n",
            ),
    );
    market(&w, &[&[&v1, &v2]], &fx).await;
    let first = plan(&w, "acme-harness", Some("1.0.0")).await.unwrap();
    w.plugins
        .plugin_install(
            &w.admin(),
            InstallRequest {
                marketplace: MARKET.into(),
                id: "acme-harness".into(),
                version: Some("1.0.0".into()),
                approve: Some(first.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
    let p = plan(&w, "acme-harness", Some("1.1.0")).await.unwrap();
    assert!(p.widened, "{:?}", p.permission_diff);
    assert!(p.requires_approval);
    let e = w
        .plugins
        .plugin_upgrade(&w.admin(), "acme-harness", UpgradeRequest::default())
        .await
        .unwrap_err();
    assert_eq!(code(&e), "permission_review_required");
}

#[tokio::test]
async fn the_digest_covers_what_the_content_brings() {
    let w = world().await;
    let fx = Fixture::new();
    let a = fx.release(
        harness(
            "acme-a",
            "1.0.0",
            json!({"hooks": [{"event": "Stop", "command": "a"}]}),
        )
        .repo("r-a"),
    );
    let b = fx.release(
        harness(
            "acme-b",
            "1.0.0",
            json!({"hooks": [{"event": "Stop", "command": "a"}]}),
        )
        .repo("r-b"),
    );
    market(&w, &[&[&a], &[&b]], &fx).await;
    let pa = plan(&w, "acme-a", None).await.unwrap();
    assert!(pa.permissions["commands"].as_array().is_some());
    let pb = plan(&w, "acme-b", None).await.unwrap();
    assert_ne!(pa.plan_digest, pb.plan_digest, "ids differ");
    assert_eq!(pa.permissions["commands"], pb.permissions["commands"]);
}

// The core wins --------------------------------------------------------------------------------

#[tokio::test]
async fn a_piece_the_core_owns_is_dropped_from_another_harness() {
    let w = world().await;
    let fx = Fixture::new();
    let h = fx.release(harness(
        "acme-harness",
        "1.0.0",
        json!({
            "steps": [{"id": "intent", "phase": "before_agent", "title": "Intent", "run": {"builtin": "acme_intent"}}],
            "credentials": [{"id": "acme", "label": "Key", "kind": "api_key", "level": "person", "env": {"X_API_TOKEN": "token"}, "provider": "acme"}],
        }),
    ));
    market(&w, &[&[&h]], &fx).await;
    install(&w, "acme-harness").await.unwrap();
    let again = wrapt_plugins::Plugins::new(wrapt_plugins::PluginsDeps {
        db: w.db.clone(),
        catalog: support::catalog(),
        official: w.official.clone(),
        safeguards: w.safeguards.clone(),
        purges: w.purges.clone(),
        prefs: w.prefs.clone(),
        policy: w.policy.clone(),
        on_change: None,
        service: None,
        template_validator: None,
        sinks: Vec::new(),
        core: wrapt_plugins_api::CoreInputs {
            step_ids: vec!["intent".into()],
            credential_ids: vec!["acme".into()],
            satisfied_providers: vec!["acme".into()],
            ..Default::default()
        },
    });
    let b = again
        .bundle(&w.admin(), "acme-harness")
        .await
        .unwrap()
        .unwrap();
    let ids: Vec<(&str, &str)> = b
        .dropped
        .iter()
        .map(|d| (d.kind.as_str(), d.id.as_str()))
        .collect();
    assert_eq!(ids, [("step", "intent"), ("credential", "acme")]);
    let hv = b.pieces.harness.unwrap();
    assert!(
        hv.get("steps").is_none() && hv.get("credentials").is_none(),
        "{hv}"
    );
    assert!(b.unmet.is_empty());
}

#[tokio::test]
async fn bundle_at_serves_an_older_version_until_purge_and_never_a_missing_one() {
    let w = world().await;
    let fx = Fixture::new();
    let v1 = fx.release(harness(
        "acme-harness",
        "1.0.0",
        json!({"egress": [{"host": "api.acme.example"}]}),
    ));
    let v2 = fx.release(harness(
        "acme-harness",
        "1.1.0",
        json!({"egress": [{"host": "api.acme.example"}]}),
    ));
    market(&w, &[&[&v1, &v2]], &fx).await;
    let cx = w.admin();
    let first = plan(&w, "acme-harness", Some("1.0.0")).await.unwrap();
    w.plugins
        .plugin_install(
            &cx,
            InstallRequest {
                marketplace: MARKET.into(),
                id: "acme-harness".into(),
                version: Some("1.0.0".into()),
                approve: Some(first.plan_digest),
                projects: Vec::new(),
            },
        )
        .await
        .unwrap();
    let old = w
        .plugins
        .bundle_at(&cx, "acme-harness", "1.0.0")
        .await
        .unwrap()
        .expect("the installed version");
    assert_eq!(old.sha256, v1.sha256);
    let p = plan(&w, "acme-harness", Some("1.1.0")).await.unwrap();
    w.plugins
        .plugin_upgrade(
            &cx,
            "acme-harness",
            UpgradeRequest {
                version: None,
                approve: Some(p.plan_digest),
            },
        )
        .await
        .unwrap();
    // The current version moved on; the older one is still answered, with its own hash.
    assert_eq!(bundles(&w).await[0].version, "1.1.0");
    let old = w
        .plugins
        .bundle_at(&cx, "acme-harness", "1.0.0")
        .await
        .unwrap()
        .expect("the older version, its files are kept");
    assert_eq!(
        (old.version.as_str(), old.sha256.as_str()),
        ("1.0.0", v1.sha256.as_str())
    );
    assert!(!old.shadowed);
    // A disabled plugin still answers a pinned version (the pin wins; only purge removes it).
    w.plugins.disable(&cx, "acme-harness").await.unwrap();
    assert!(
        w.plugins
            .bundle_at(&cx, "acme-harness", "1.0.0")
            .await
            .unwrap()
            .is_some()
    );
    // Unknown versions and plugins are `None`.
    assert!(
        w.plugins
            .bundle_at(&cx, "acme-harness", "9.9.9")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        w.plugins
            .bundle_at(&cx, "nope", "1.0.0")
            .await
            .unwrap()
            .is_none()
    );
    // Purge removes the files: `None` for both versions.
    w.plugins.remove(&cx, "acme-harness").await.unwrap();
    w.plugins
        .purge(&cx, "acme-harness", "acme-harness")
        .await
        .unwrap();
    assert!(
        w.plugins
            .bundle_at(&cx, "acme-harness", "1.0.0")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        w.plugins
            .bundle_at(&cx, "acme-harness", "1.1.0")
            .await
            .unwrap()
            .is_none()
    );
}
