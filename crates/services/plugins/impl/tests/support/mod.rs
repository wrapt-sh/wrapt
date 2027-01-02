//! A world for the plugins service's tests: a migrated database (every first-party plugin
//! installed and enabled by the migration), a catalog shaped like the manifests with a few plugins
//! made removable, fake privacy safeguards and a recording purge handler. Fictional data only.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::ManualClock;
use wrapt_db::Db;
use wrapt_plugins::{OfficialMarketplace, Plugins, PluginsDeps, PluginsPolicy};
use wrapt_plugins_api::{
    ContentBundle, ContentSink, CoreInputs, MintedAccount, PluginPref, PluginPrefsStore,
    PluginPurge, PluginPurges, PluginState, PluginsError, PurgeBlocker, PurgeCtx, PurgeFailure,
    PurgeSafeguards, ServiceAccountSpec, ServiceIdentity, ServiceTierDeps, ServiceVault,
    TemplateValidator,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

pub mod fake_service;
pub mod market;
pub mod service;

pub const MAYA: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0001));
pub const TOM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0002));
pub const IVY: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0004));

/// Plugins the tests may remove (no plugin is removable in the real manifests today).
pub const REMOVABLE: &[&str] = &["meetings", "crm", "tasks", "analytics", "notes", "ab-tests"];

/// Plugins that the test catalog makes require `analytics` (the real manifests declare it optional).
pub const FIXTURE_DEPENDENTS: &[&str] =
    &["ab-tests", "product-analytics", "revenue", "web-analytics"];

/// A synthetic plugin that is never removable and has no purge handler. Tests use it as the
/// "fixed" example, so they do not depend on whether a first-party module is removable.
pub const FIXTURE_FIXED: &str = "fixture-fixed";

/// The catalog the tests run with: the real manifests, with [`REMOVABLE`] made removable.
pub fn catalog() -> wrapt_plugins::PluginCatalog {
    catalog_with(Vec::new())
}

/// [`catalog`] plus `extra` entries (a later entry replaces an earlier one with the same id).
pub fn catalog_with(extra: Vec<wrapt_plugins::CatalogEntry>) -> wrapt_plugins::PluginCatalog {
    let root = wrapt_testkit::workspace_root().join("crates/modules");
    let mut entries = Vec::new();
    for dir in std::fs::read_dir(root).unwrap() {
        let path = dir.unwrap().path().join("wrapt-plugin.json");
        if path.is_file() {
            let m = wrapt_plugin_sdk::manifest::read_with(
                &path,
                &wrapt_plugin_sdk::manifest::Options { first_party: true },
            )
            .unwrap();
            let mut e = wrapt_plugins::CatalogEntry::from_manifest(&m);
            if REMOVABLE.contains(&e.id.as_str()) {
                e.removable = true;
            }
            // Fixture edge: no real manifest `requires` a removable plugin any more (the
            // `removable-required` rule), so the required-by refusals are tested on this one.
            if FIXTURE_DEPENDENTS.contains(&e.id.as_str()) {
                e.requires.insert("analytics".to_owned());
            }
            entries.push(e);
        }
    }
    entries.push(wrapt_plugins::CatalogEntry {
        id: FIXTURE_FIXED.to_owned(),
        name: "Fixture (fixed)".to_owned(),
        removable: false,
        core: false,
        requires: std::collections::BTreeSet::new(),
        ranges: std::collections::BTreeMap::new(),
        key_prefixes: std::collections::BTreeSet::new(),
        opt_in: false,
        manifest: None,
        foundation: false,
        optional: std::collections::BTreeSet::new(),
        native: true,
    });
    // The opt-in connector of CM6a (a first-party plugin in the integrations service).
    let meta = wrapt_plugin_sdk::manifest::read_with(
        wrapt_testkit::workspace_root()
            .join("crates/services/integrations/meta_ads/wrapt-plugin.json"),
        &wrapt_plugin_sdk::manifest::Options { first_party: true },
    )
    .unwrap();
    entries.push(wrapt_plugins::CatalogEntry::from_manifest(&meta));
    // The opt-in LinkedIn Ads connector of CM6c.
    let linkedin = wrapt_plugin_sdk::manifest::read_with(
        wrapt_testkit::workspace_root()
            .join("crates/services/integrations/linkedin_ads/wrapt-plugin.json"),
        &wrapt_plugin_sdk::manifest::Options { first_party: true },
    )
    .unwrap();
    entries.push(wrapt_plugins::CatalogEntry::from_manifest(&linkedin));
    entries.extend(extra);
    wrapt_plugins::PluginCatalog::new(entries)
}

/// The official marketplace of a build without keys. The tests do not use the file of the
/// repository: it changes when the real keys are there.
pub fn without_keys() -> OfficialMarketplace {
    OfficialMarketplace {
        id: "wrapt-official".to_owned(),
        name: "Wrapt".to_owned(),
        url: "https://marketplace.example/wrapt".to_owned(),
        keys: Vec::new(),
        checkpoint: None,
    }
}

/// The fake privacy side: whatever the test sets.
#[derive(Default)]
pub struct FakeSafeguards {
    pub blockers: Mutex<Vec<PurgeBlocker>>,
    pub calls: AtomicUsize,
}

#[async_trait]
impl PurgeSafeguards for FakeSafeguards {
    async fn blockers(&self, _cx: &Ctx, _plugin: &str) -> Result<Vec<PurgeBlocker>, PluginsError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.blockers.lock().unwrap().clone())
    }
}

/// A purge handler that records its calls and can be made to fail.
pub struct RecordingPurge {
    pub plugin: &'static str,
    pub calls: AtomicUsize,
    pub fail: std::sync::atomic::AtomicBool,
}

impl RecordingPurge {
    pub fn new(plugin: &'static str) -> Arc<Self> {
        Arc::new(Self {
            plugin,
            calls: AtomicUsize::new(0),
            fail: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

#[async_trait]
impl PluginPurge for RecordingPurge {
    fn plugin(&self) -> &str {
        self.plugin
    }
    async fn purge(&self, ctx: PurgeCtx<'_>) -> Result<(), PurgeFailure> {
        assert_eq!(ctx.plugin, self.plugin);
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(PurgeFailure("fixture failure".to_owned()));
        }
        Ok(())
    }
}

/// An in-memory store of preferences keyed like the real rows (the real store has its own tests in
/// `wrapt-identity`).
#[derive(Default)]
pub struct FakePrefs {
    pub rows: Mutex<std::collections::BTreeMap<(Uuid, String, String), serde_json::Value>>,
}

#[async_trait]
impl PluginPrefsStore for FakePrefs {
    async fn list(&self, cx: &Ctx, plugin: &str) -> Result<Vec<PluginPref>, PluginsError> {
        let me = cx.principal().user_id.as_uuid();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|((u, p, _), _)| *u == me && p == plugin)
            .map(|((_, _, k), v)| PluginPref {
                key: k.clone(),
                value: v.clone(),
                updated_at: cx.now(),
            })
            .collect())
    }
    async fn put(
        &self,
        cx: &Ctx,
        plugin: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, PluginsError> {
        let me = cx.principal().user_id.as_uuid();
        self.rows
            .lock()
            .unwrap()
            .insert((me, plugin.to_owned(), key.to_owned()), value.clone());
        Ok(PluginPref {
            key: key.to_owned(),
            value,
            updated_at: cx.now(),
        })
    }
    async fn delete(&self, cx: &Ctx, plugin: &str, key: &str) -> Result<(), PluginsError> {
        let me = cx.principal().user_id.as_uuid();
        self.rows
            .lock()
            .unwrap()
            .remove(&(me, plugin.to_owned(), key.to_owned()));
        Ok(())
    }
}

/// The policy of the tests: the settings' defaults, switchable per test, with a store directory
/// of its own.
pub struct TestPolicy {
    pub allow_local: std::sync::atomic::AtomicBool,
    pub auto_approve: std::sync::atomic::AtomicBool,
    pub check_updates: std::sync::atomic::AtomicBool,
    pub store: tempfile::TempDir,
}

impl PluginsPolicy for TestPolicy {
    fn allow_local_sources(&self) -> bool {
        self.allow_local.load(Ordering::SeqCst)
    }
    fn store_dir(&self) -> std::path::PathBuf {
        self.store.path().to_path_buf()
    }
    fn auto_approve_unwidened_upgrades(&self) -> bool {
        self.auto_approve.load(Ordering::SeqCst)
    }
    fn check_updates(&self) -> bool {
        self.check_updates.load(Ordering::SeqCst)
    }
    fn core_version(&self) -> semver::Version {
        semver::Version::new(1, 0, 0)
    }
}

/// One account the fake identity minted.
#[derive(Debug, Clone)]
pub struct FakeAccount {
    pub id: Uuid,
    pub spec: ServiceAccountSpec,
    pub token: String,
    pub revoked: bool,
}

/// An in-memory stand-in for the identity side: records what the plugins service asked for, so a
/// test can say exactly what a token holds. The real accounts have their own tests in
/// `wrapt-identity` and `wrapt-app`.
pub struct FakeIdentity {
    pub accounts: Mutex<Vec<FakeAccount>>,
    /// Makes the next `create` fail.
    pub fail_create: std::sync::atomic::AtomicBool,
    /// The number of `create` calls that still succeed before one fails; `usize::MAX` is off.
    pub fail_create_after: std::sync::atomic::AtomicUsize,
    /// Makes the next `revoke` fail.
    pub fail_revoke: std::sync::atomic::AtomicBool,
}

impl Default for FakeIdentity {
    fn default() -> Self {
        Self {
            accounts: Mutex::default(),
            fail_create: std::sync::atomic::AtomicBool::new(false),
            fail_create_after: std::sync::atomic::AtomicUsize::new(usize::MAX),
            fail_revoke: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl FakeIdentity {
    pub fn live(&self) -> Vec<FakeAccount> {
        self.accounts
            .lock()
            .unwrap()
            .iter()
            .filter(|a| !a.revoked)
            .cloned()
            .collect()
    }
    pub fn all(&self) -> Vec<FakeAccount> {
        self.accounts.lock().unwrap().clone()
    }
    pub fn token_live(&self, token: &str) -> bool {
        self.live().iter().any(|a| a.token == token)
    }
}

#[async_trait]
impl ServiceIdentity for FakeIdentity {
    async fn create(
        &self,
        cx: &Ctx,
        spec: &ServiceAccountSpec,
    ) -> Result<MintedAccount, PluginsError> {
        if self.fail_create.swap(false, Ordering::SeqCst) {
            return Err(PluginsError::Internal);
        }
        let left = self.fail_create_after.load(Ordering::SeqCst);
        if left != usize::MAX {
            if left == 0 {
                self.fail_create_after.store(usize::MAX, Ordering::SeqCst);
                return Err(PluginsError::Internal);
            }
            self.fail_create_after.store(left - 1, Ordering::SeqCst);
        }
        let mut accounts = self.accounts.lock().unwrap();
        if accounts
            .iter()
            .any(|a| !a.revoked && a.spec.plugin_id == spec.plugin_id)
        {
            return Err(PluginsError::Internal);
        }
        let n = accounts.len();
        let token = format!("hrn_plg_{n:04}{}", Uuid::now_v7().simple());
        let id = Uuid::now_v7();
        accounts.push(FakeAccount {
            id,
            spec: spec.clone(),
            token: token.clone(),
            revoked: false,
        });
        Ok(MintedAccount {
            account_id: id,
            token_prefix: token.chars().take(20).collect(),
            token,
            expires_at: cx.now(),
        })
    }

    async fn renarrow(
        &self,
        _cx: &Ctx,
        account_id: Uuid,
        spec: &ServiceAccountSpec,
    ) -> Result<(), PluginsError> {
        let mut accounts = self.accounts.lock().unwrap();
        let a = accounts
            .iter_mut()
            .find(|a| a.id == account_id && !a.revoked)
            .ok_or(PluginsError::NotFound)?;
        a.spec = spec.clone();
        Ok(())
    }

    async fn revoke(&self, _cx: &Ctx, account_id: Uuid) -> Result<(), PluginsError> {
        if self.fail_revoke.swap(false, Ordering::SeqCst) {
            return Err(PluginsError::Internal);
        }
        for a in self.accounts.lock().unwrap().iter_mut() {
            if a.id == account_id {
                a.revoked = true;
            }
        }
        Ok(())
    }
}

/// A vault that "seals" by reversing the secret behind a label: enough to prove that what is
/// stored is not the secret and that it round-trips. The real envelope encryption has its own
/// tests in `wrapt-integrations`.
#[derive(Default)]
pub struct FakeVault;

#[async_trait]
impl ServiceVault for FakeVault {
    async fn seal(&self, plugin_id: &str, secret: &str) -> Result<String, PluginsError> {
        Ok(format!(
            "sealed:{plugin_id}:{}",
            secret.chars().rev().collect::<String>()
        ))
    }
    async fn open(&self, plugin_id: &str, sealed: &str) -> Result<String, PluginsError> {
        sealed
            .strip_prefix(&format!("sealed:{plugin_id}:"))
            .map(|r| r.chars().rev().collect())
            .ok_or(PluginsError::Internal)
    }
}

pub struct World {
    pub policy: Arc<TestPolicy>,
    pub test: TestDb,
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub safeguards: Arc<FakeSafeguards>,
    pub purges: PluginPurges,
    pub prefs: Arc<FakePrefs>,
    pub identity: Arc<FakeIdentity>,
    pub vault: Arc<FakeVault>,
    /// Whether this world has the service-tier pieces ([`World::with_service`]).
    pub service: Option<ServiceTierDeps>,
    pub plugins: Plugins,
    /// The catalog the service runs with.
    pub catalog: wrapt_plugins::PluginCatalog,
    /// The official marketplace that is part of the build.
    pub official: OfficialMarketplace,
    pub template_validator: Option<Arc<dyn TemplateValidator>>,
    pub sinks: Vec<Arc<dyn ContentSink>>,
}

impl World {
    pub async fn new() -> Self {
        Self::with(None, Vec::new()).await
    }

    /// A world whose plugins service has identity and the vault (fakes), so service-tier plugins
    /// install (PL8).
    pub async fn with_service() -> Self {
        Self::build(None, Vec::new(), true, Vec::new()).await
    }

    pub async fn with(
        template_validator: Option<Arc<dyn TemplateValidator>>,
        sinks: Vec<Arc<dyn ContentSink>>,
    ) -> Self {
        Self::build(template_validator, sinks, false, Vec::new()).await
    }

    /// A world whose catalog also holds `extra` fixture entries (their rows are added with
    /// [`World::add_native`]).
    pub async fn with_entries(extra: Vec<wrapt_plugins::CatalogEntry>) -> Self {
        Self::build(None, Vec::new(), false, extra).await
    }

    async fn build(
        template_validator: Option<Arc<dyn TemplateValidator>>,
        sinks: Vec<Arc<dyn ContentSink>>,
        with_service: bool,
        extra: Vec<wrapt_plugins::CatalogEntry>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        sqlx::raw_sql(
            "GRANT USAGE ON SCHEMA audit TO harness_plugins; \
             GRANT INSERT ON audit.entry TO harness_plugins",
        )
        .execute(test.admin())
        .await
        .unwrap();
        let db = test.db().clone();
        let clock = manual_clock();
        let safeguards = Arc::new(FakeSafeguards::default());
        let purges = PluginPurges::default();
        let prefs = Arc::new(FakePrefs::default());
        let policy = Arc::new(TestPolicy {
            allow_local: std::sync::atomic::AtomicBool::new(false),
            auto_approve: std::sync::atomic::AtomicBool::new(false),
            check_updates: std::sync::atomic::AtomicBool::new(true),
            store: tempfile::tempdir().unwrap(),
        });
        let identity = Arc::new(FakeIdentity::default());
        let vault = Arc::new(FakeVault);
        let service = with_service.then(|| ServiceTierDeps {
            identity: identity.clone(),
            vault: vault.clone(),
        });
        let catalog = catalog_with(extra);
        let official = without_keys();
        let plugins = Plugins::new(PluginsDeps {
            policy: policy.clone(),
            db: db.clone(),
            catalog: catalog.clone(),
            official: official.clone(),
            safeguards: safeguards.clone(),
            purges: purges.clone(),
            prefs: prefs.clone(),
            on_change: None,
            service: service.clone(),
            template_validator: template_validator.clone(),
            sinks: sinks.clone(),
            core: CoreInputs::default(),
        });
        Self {
            identity,
            vault,
            service,
            policy,
            test,
            db,
            clock,
            safeguards,
            purges,
            prefs,
            plugins,
            catalog,
            official,
            template_validator,
            sinks,
        }
    }

    /// Installs the synthetic [`FIXTURE_FIXED`] plugin, enabled (a row the migration does not
    /// create, so the tests that count the first-party plugins are unaffected).
    pub async fn add_fixture_fixed(&self) {
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
             VALUES ($1, 'first-party', 'native', 'module', '0.0.0', 'enabled')",
        )
        .bind(FIXTURE_FIXED)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// Installs a fixture native plugin row in `state` (a row the migration does not create).
    pub async fn add_native(&self, id: &str, state: PluginState) {
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version, state) \
             VALUES ($1, 'first-party', 'native', 'module', '0.0.0', $2)",
        )
        .bind(id)
        .bind(state.as_str())
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// A plugin's `cascade_from`.
    pub async fn cascade_from_of(&self, id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT cascade_from FROM plugins.plugin WHERE id = $1")
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub fn now(&self) -> wrapt_core::Timestamp {
        use wrapt_core::time::Clock as _;
        self.clock.now()
    }

    pub fn cx(&self, user: UserId, role: Role, kind: PrincipalKind) -> Ctx {
        let p = Principal::new(user, role, kind).with_auth_time(self.now());
        ctx_for(p, self.clock.clone())
    }

    pub fn admin(&self) -> Ctx {
        self.cx(MAYA, Role::Admin, PrincipalKind::Session)
    }
    pub fn member(&self) -> Ctx {
        self.cx(TOM, Role::Member, PrincipalKind::Session)
    }
    pub fn guest(&self) -> Ctx {
        self.cx(IVY, Role::Guest, PrincipalKind::Session)
    }
    pub fn agent(&self) -> Ctx {
        self.cx(MAYA, Role::Admin, PrincipalKind::Agent)
    }

    /// A second service over the same database, with the same dependencies: what a restart or
    /// another process would have (no in-memory state is shared).
    pub fn rebuilt(&self) -> Plugins {
        Plugins::new(PluginsDeps {
            db: self.db.clone(),
            catalog: self.catalog.clone(),
            official: self.official.clone(),
            safeguards: self.safeguards.clone(),
            purges: self.purges.clone(),
            prefs: self.prefs.clone(),
            policy: self.policy.clone(),
            on_change: None,
            service: self.service.clone(),
            template_validator: self.template_validator.clone(),
            sinks: self.sinks.clone(),
            core: CoreInputs::default(),
        })
    }

    /// Starts a build whose official marketplace is `official`, on the same database.
    pub async fn start_with(&mut self, official: OfficialMarketplace) {
        self.official = official;
        self.plugins = self.rebuilt();
        let cx = Ctx::system("plugins.start", self.clock.clone());
        self.plugins.write_official(&cx).await.unwrap();
    }

    /// Records a released plugin as installed from the marketplace `fixture-market` (rows only,
    /// as the installer leaves them), its manifest stored, and writes its files to
    /// `<store>/by-hash/<sha256>/`.
    pub async fn install_fixture(&self, r: &market::Released) {
        let release = &r.release;
        sqlx::query(
            "INSERT INTO plugins.marketplace (id, url, trust) \
             VALUES ('fixture-market', 'fixture', 'unverified') ON CONFLICT (id) DO NOTHING",
        )
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO plugins.plugin (id, marketplace_id, tier, kind, installed_version) \
             VALUES ($1, 'fixture-market', $2, $3, $4) \
             ON CONFLICT (id) DO UPDATE SET installed_version = EXCLUDED.installed_version",
        )
        .bind(&release.id)
        .bind(&release.tier)
        .bind(&release.kind)
        .bind(&release.version)
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO plugins.plugin_version (plugin_id, version, \"commit\", sha256, manifest) \
             VALUES ($1, $2, $3, $4, $5)",
        )
        .bind(&release.id)
        .bind(&release.version)
        .bind(&r.commit)
        .bind(&r.sha256)
        .bind(release.manifest())
        .execute(self.test.admin())
        .await
        .unwrap();
        let dir = self.policy.store.path().join("by-hash").join(&r.sha256);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("wrapt-plugin.json"),
            release.manifest().to_string(),
        )
        .unwrap();
    }

    /// Sets a plugin's stored state directly (a test fixture).
    pub async fn set_state(&self, id: &str, state: PluginState) {
        sqlx::query("UPDATE plugins.plugin SET state = $2 WHERE id = $1")
            .bind(id)
            .bind(state.as_str())
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    pub async fn state_of(&self, id: &str) -> String {
        sqlx::query_scalar("SELECT state FROM plugins.plugin WHERE id = $1")
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn audit_actions(&self) -> Vec<String> {
        sqlx::query("SELECT action FROM audit.entry WHERE action LIKE 'plugins.%' ORDER BY id")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("action"))
            .collect()
    }

    pub async fn audit_details(&self, action: &str) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT details FROM audit.entry WHERE action = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(action)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }
}

/// A sink that records what it was told.
#[derive(Default)]
pub struct RecordingSink {
    pub calls: Mutex<Vec<(String, Option<ContentBundle>)>>,
}

impl ContentSink for RecordingSink {
    fn on_change(&self, plugin_id: &str, bundle: Option<&ContentBundle>) {
        self.calls
            .lock()
            .unwrap()
            .push((plugin_id.to_owned(), bundle.cloned()));
    }
}

/// A template validator that refuses a source containing `INVALID`.
pub struct FakeValidator;

impl TemplateValidator for FakeValidator {
    fn validate(&self, source: &str) -> Result<(), String> {
        if source.contains("INVALID") {
            Err("the template breaks a loop rule".to_owned())
        } else {
            Ok(())
        }
    }

    /// The Loops rule that matters here: an id is declared once per plugin.
    fn validate_all(&self, sources: &[String]) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        for source in sources {
            let id = source
                .lines()
                .find_map(|l| l.strip_prefix("id = "))
                .unwrap_or_default();
            if !seen.insert(id.to_owned()) {
                return Err(format!("template {id} is declared twice"));
            }
        }
        Ok(())
    }
}
