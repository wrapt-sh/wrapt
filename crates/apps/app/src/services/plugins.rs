//! Root-owned adapter of the plugins service (ADR-0115, PL1b): its schema and migrator, the
//! `/api/v1/plugins` routes, the catalog of first-party manifests and the seams the service leaves
//! to the composition (the purge safeguards, the purge handlers).
//!
//! The purge safeguards ask the privacy service; a plugin without a purge handler is refused
//! (`plugin_purge_unsupported`) until its module registers one.

#[cfg(feature = "bundled-plugins")]
use std::collections::BTreeMap;
use std::sync::Arc;
#[cfg(feature = "bundled-plugins")]
use std::sync::LazyLock;

use async_trait::async_trait;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_plugins::{OfficialMarketplace, PluginCatalog, Plugins, PluginsDeps};
use wrapt_plugins_api::{
    ContentBundle, ContentFilter, ContentRegistry, ContentSink, MintedAccount, PluginPref,
    PluginPrefsStore, PluginPurges, PluginsError, PurgeBlocker, PurgeSafeguards,
    ServiceAccountSpec, ServiceIdentity, ServiceTierDeps, ServiceVault, TemplateValidator,
};
use wrapt_shell::{StepSource, StepSpec, StepSpecKind};

use wrapt_core::FieldError;
use wrapt_settings::{SettingKey, SettingSpec, Settings};

use crate::plugins_gen::MANIFESTS;
use crate::{AppBuilder, BuildError, Platform};

/// `plugins.allow_local_sources` (default off): accept a marketplace or plugin source that is a
/// path or `file://` URL on the server (PL3b D5). Off in production; tests and the template's
/// walkthrough turn it on.
pub const ALLOW_LOCAL_SOURCES: SettingKey<bool> =
    SettingKey::new("plugins.allow_local_sources", || false);

/// `plugins.store_dir`: where installed content lives, `<dir>/by-hash/<sha256>` (PL3b D6). The
/// images mount a volume at `/var/lib/wrapt/plugins` and set the environment variable
/// `WRAPT_PLUGINS_STORE_DIR` to it; `var/plugins` is a local run.
pub const STORE_DIR: SettingKey<String> = SettingKey::new("plugins.store_dir", || {
    store_dir_default(|n| std::env::var(n).ok())
});

/// The default of [`STORE_DIR`] from the process environment (a moved computer reads it with no
/// app built).
#[must_use]
pub(crate) fn default_store_dir() -> String {
    store_dir_default(|n| std::env::var(n).ok())
}

/// The default of [`STORE_DIR`] from the environment reader `get`: `WRAPT_PLUGINS_STORE_DIR`
/// or its newer or older spelling (ADR-0124), else the built-in directory.
fn store_dir_default(get: impl Fn(&str) -> Option<String>) -> String {
    wrapt_core::legacy_env::lookup("WRAPT_PLUGINS_STORE_DIR", get)
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| wrapt_plugins::DEFAULT_STORE_DIR.to_owned())
}

/// `plugins.auto_approve_unwidened_upgrades` (default off): an upgrade that adds no permission
/// needs no admin approval (PL3b D7, ADR-0115 section 5).
pub const AUTO_APPROVE_UNWIDENED_UPGRADES: SettingKey<bool> =
    SettingKey::new("plugins.auto_approve_unwidened_upgrades", || false);

/// `plugins.check_updates` (default on): the server reads the list of each marketplace once a day.
/// `WRAPT_PLUGINS_CHECK_UPDATES=false` switches it off before the server starts for the first time;
/// what an administrator chooses here wins over it.
pub const CHECK_UPDATES: SettingKey<bool> = SettingKey::new("plugins.check_updates", || {
    check_updates_default(|n| std::env::var(n).ok())
});

/// The default of [`CHECK_UPDATES`] from the environment reader `get`. Whoever sets the variable
/// wants the check off, so only a plain yes leaves it on.
fn check_updates_default(get: impl Fn(&str) -> Option<String>) -> bool {
    get("WRAPT_PLUGINS_CHECK_UPDATES").is_none_or(|v| {
        let v = v.trim().to_ascii_lowercase();
        ["", "true", "1", "yes", "on"].contains(&v.as_str())
    })
}

// The validator type is `fn(&T)`, and `T` is `String`.
#[allow(clippy::ptr_arg)]
fn store_dir_ok(value: &String) -> Result<(), Vec<FieldError>> {
    let ok = !value.trim().is_empty() && value.len() <= 500 && !value.chars().any(char::is_control);
    if ok {
        Ok(())
    } else {
        Err(vec![FieldError::new(
            "/value",
            "invalid",
            "The store directory is a path of 1 to 500 characters without control characters.",
        )])
    }
}

/// The settings of the plugins service, registered by [`register`].
#[must_use]
pub fn settings() -> Vec<SettingSpec> {
    vec![
        ALLOW_LOCAL_SOURCES
            .spec()
            .description("Allow marketplaces and plugins from a local path or file:// URL")
            .build(),
        STORE_DIR
            .spec()
            .description("Directory where installed plugin content is stored")
            .validate(store_dir_ok)
            .build(),
        AUTO_APPROVE_UNWIDENED_UPGRADES
            .spec()
            .description(
                "Upgrade plugins without admin approval when the upgrade adds no permission",
            )
            .build(),
        CHECK_UPDATES
            .spec()
            .description("Look for plugin updates once a day, without installing them")
            .build(),
    ]
}

/// [`PluginsPolicy`] over the runtime settings: every call reads the cached value, so an admin's
/// change applies to the next request.
pub(crate) struct SettingsPolicy {
    settings: Settings,
    core_version: semver::Version,
}

impl SettingsPolicy {
    /// `release` is the version of this build (`[release] version`).
    pub(crate) fn new(settings: Settings, release: &str) -> Self {
        Self {
            settings,
            core_version: core_version(release),
        }
    }
}

impl wrapt_plugins::PluginsPolicy for SettingsPolicy {
    fn allow_local_sources(&self) -> bool {
        self.settings.get(&ALLOW_LOCAL_SOURCES)
    }
    fn store_dir(&self) -> std::path::PathBuf {
        std::path::PathBuf::from(self.settings.get(&STORE_DIR))
    }
    fn auto_approve_unwidened_upgrades(&self) -> bool {
        self.settings.get(&AUTO_APPROVE_UNWIDENED_UPGRADES)
    }
    fn check_updates(&self) -> bool {
        self.settings.get(&CHECK_UPDATES)
    }
    fn core_version(&self) -> semver::Version {
        self.core_version.clone()
    }
}

/// What the first-party manifests say about each plugin: the `removable` and `core` flags and the
/// `requires` lists the service enforces.
///
/// # Panics
/// Never for a built binary: the manifests are embedded files that `plugin-check` validates in CI.
#[must_use]
pub fn first_party_catalog() -> PluginCatalog {
    PluginCatalog::from_manifest_texts(MANIFESTS.iter().copied())
        .unwrap_or_else(|e| unreachable!("an embedded first-party manifest is invalid: {e}"))
        .with_absent(crate::absent::ids())
}

/// What each first-party plugin adds to the Directory (`provides.directory`), by plugin id; a
/// plugin that adds nothing is left out.
#[cfg(feature = "bundled-plugins")]
pub(crate) fn first_party_directory()
-> &'static BTreeMap<String, wrapt_plugin_sdk::directory::ProvidesDirectory> {
    static DECLARED: LazyLock<BTreeMap<String, wrapt_plugin_sdk::directory::ProvidesDirectory>> =
        LazyLock::new(|| {
            let options = wrapt_plugin_sdk::manifest::Options { first_party: true };
            MANIFESTS
                .iter()
                .filter_map(|text| wrapt_plugin_sdk::manifest::parse_with(text, &options).ok())
                .map(|m| (m.plugin.id, m.provides.directory))
                .filter(|(_, provides)| !provides.is_empty())
                .collect()
        });
    &DECLARED
}

/// The service's migrator and routes.
pub(crate) fn register(app: &mut AppBuilder) {
    app.service(wrapt_plugins_api::MODULE, wrapt_plugins::SCHEMA)
        .migrations(wrapt_plugins::migrator_spec());
    for spec in settings() {
        app.setting(spec);
    }
    // The service tier (PL8): the events the service registers, the consumer that queues webhook
    // deliveries on the public feed, and the jobs that deliver them and check health. The plugins
    // schema holds no `jobs` grants, so deliveries are driven by a claim on the row (a scheduled
    // sweep, and an eager task right after queueing), not one enqueued job per delivery.
    app.events(wrapt_plugins::module_events());
    let source_gate = app.plugin_gate.clone();
    app.consumer(wrapt_plugins::webhook_consumer(Arc::new(move || {
        source_gate.service().cloned()
    })));
    app.job_kind_with(|p| service_job(&p.plugins, ServiceJob::CheckHealth));
    app.job_kind_with(|p| service_job(&p.plugins, ServiceJob::DeliverWebhooks));
    app.job_kind_with(|p| service_job(&p.plugins, ServiceJob::SweepDeliveries));
    app.job_kind_with(|p| service_job(&p.plugins, ServiceJob::CheckUpdates));
    app.schedule(service_schedule(ServiceJob::CheckHealth, "* * * * *"))
        .schedule(service_schedule(ServiceJob::DeliverWebhooks, "* * * * *"))
        .schedule(service_schedule(ServiceJob::SweepDeliveries, "17 3 * * *"))
        .schedule(service_schedule(ServiceJob::CheckUpdates, "41 * * * *"));
    app.routes_with(|p| {
        wrapt_plugins::routes(
            Arc::new(p.plugins.clone()),
            Arc::new(p.plugins.clone()),
            Arc::new(p.plugins.clone()),
        )
        .merge(wrapt_plugins::service_routes(
            Arc::new(p.plugins.clone()),
            Arc::new(p.plugins.clone()),
        ))
    });
    // The C15 handler of `plugins.plugin_data` (PL8 A3): registered whatever the plugins' states,
    // until a plugin's purge deletes its documents.
    app.privacy_with(|p| {
        wrapt_plugins::privacy_entry(Arc::new(wrapt_plugins::PluginsPrivacy::new(p.db.clone())))
    });
    // `plugins:read` is a scope module of its own (ADR-0115 A3): the id is registered before the
    // tool's scopes are validated.
    let _ = wrapt_core::principal::register_plugin_module(wrapt_plugins_api::MODULE);
    let gate = app.plugin_gate.clone();
    app.mcp_tool(list_tool(gate));
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct ListedPlugin {
    /// The plugin id.
    id: String,
    /// The display name.
    name: String,
    /// The installed version.
    version: String,
    /// `native`, `service` or `content`.
    tier: String,
    /// `module`, `skin`, ...
    kind: String,
    /// `enabled`, `disabled`, `maintenance` or `purged`.
    state: String,
    /// Whether the manifest allows removal.
    removable: bool,
}

#[derive(serde::Serialize, schemars::JsonSchema)]
struct ListOutput {
    /// Every installed plugin.
    plugins: Vec<ListedPlugin>,
}

#[derive(serde::Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct ListInput {}

/// `plugins.list` (ADR-0115 A3): which plugins are installed and in which state, for people and
/// agents (`plugins:read`). Administration is REST only and needs `plugins:admin`.
fn list_tool(gate: crate::plugin_gate::PluginGate) -> wrapt_mcp_api::ToolSpec {
    use wrapt_mcp_api::{Access, ToolError, ToolOutput, ToolSpec, Toolset};
    ToolSpec {
        name: "plugins.list",
        title: "List plugins",
        description: "plugins, modules, installed, enabled, disabled, state, capabilities, what \
            is available. Lists the installed plugins with id, name, version, tier, kind, state \
            (enabled, disabled, maintenance, purged) and whether each can be removed. A module \
            that is not enabled has no routes or tools until an admin enables it.",
        toolset: Toolset::Core,
        access: Access::Read,
        scopes: &["plugins:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: || schemars::schema_for!(ListInput),
        output: || schemars::schema_for!(ListOutput),
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let gate = gate.clone();
            Box::pin(async move {
                let unavailable = || {
                    ToolError::new(
                        wrapt_core::ErrorCode::ServiceUnavailable,
                        "plugins are unavailable",
                    )
                };
                let plugins = gate.service().ok_or_else(unavailable)?;
                let views = wrapt_plugins_api::PluginsService::list(plugins, &call.cx)
                    .await
                    .map_err(|e| match e {
                        PluginsError::Forbidden => ToolError::new(
                            wrapt_core::ErrorCode::Forbidden,
                            "requires plugins:read",
                        ),
                        _ => unavailable(),
                    })?;
                let out = ListOutput {
                    plugins: views
                        .into_iter()
                        .map(|v| ListedPlugin {
                            id: v.id,
                            name: v.name,
                            version: v.version,
                            tier: v.tier,
                            kind: v.kind,
                            state: v.state.as_str().to_owned(),
                            removable: v.removable,
                        })
                        .collect(),
                };
                Ok(ToolOutput::ok(
                    serde_json::to_value(out).map_err(|_| unavailable())?,
                ))
            })
        }),
    }
}

/// The purge safeguards over the privacy service (ADR-0115 A1): an open request that may touch the
/// plugin's data, a legal hold on it and handler tasks still waiting for external deletions each
/// keep the plugin in `maintenance`. A privacy failure refuses the purge: it never proceeds blind.
struct PrivacySafeguards {
    privacy: wrapt_privacy::Privacy,
    /// Holds the plugins service once it is built.
    gate: crate::plugin_gate::PluginGate,
    /// The Directory's read side: people and organizations that a plugin asserts there count as
    /// the plugin's data (ADR-0126 section 10).
    #[cfg(feature = "bundled-plugins")]
    directory: Arc<dyn wrapt_directory_api::DirectoryReads>,
}

#[async_trait]
impl PurgeSafeguards for PrivacySafeguards {
    async fn blockers(&self, cx: &Ctx, plugin: &str) -> Result<Vec<PurgeBlocker>, PluginsError> {
        let mut modules: Vec<String> = namespace_owners()
            .into_iter()
            .filter(|(_, owner)| owner == plugin)
            .map(|(module, _)| module)
            .collect();
        // A plugin that is a program of its own is one module.
        modules.extend(
            self.gate
                .service()
                .and_then(Plugins::process_plugins)
                .and_then(|programs| programs.module_of(plugin)),
        );
        // A plugin that owns no module of its own (a service or a content plugin) keeps its data
        // with the shared `plugins` C15 handler: that handler's pending tasks block its purge
        // like a native module's do.
        if modules.is_empty() {
            modules.push(wrapt_plugins_api::MODULE.to_owned());
        }
        // Analytics keeps its metrics, annotations and event definitions in the graph module
        // `product`: holds on those entities (direct or inherited) block its purge (PL7).
        #[cfg(feature = "bundled-plugins")]
        let owned: Vec<wrapt_privacy::OwnedEntities<'_>> = if plugin == "analytics" {
            vec![wrapt_privacy::OwnedEntities {
                module: wrapt_analytics::GRAPH_MODULE,
                entity_types: wrapt_analytics::OWNED_ENTITY_TYPES,
            }]
        } else {
            Vec::new()
        };
        #[cfg(not(feature = "bundled-plugins"))]
        let owned: Vec<wrapt_privacy::OwnedEntities<'_>> = Vec::new();
        // The people and organizations other plugins asserted live in the Directory since release
        // R2: what the purged plugin asserts there counts as its data (the Directory's own purge
        // is covered by its graph module and handler).
        #[cfg(feature = "bundled-plugins")]
        let asserted = crate::modules::directory::purge::AssertedInDirectory {
            directory: self.directory.as_ref(),
            cx,
            plugin,
        };
        #[cfg(feature = "bundled-plugins")]
        let asserted =
            (plugin != wrapt_directory_api::MODULE).then_some(wrapt_privacy::AssertedData {
                task_module: wrapt_directory_api::MODULE,
                entities: &asserted,
            });
        // Nothing of ours keeps records of a plugin besides its own handler.
        #[cfg(not(feature = "bundled-plugins"))]
        let asserted = {
            let _ = cx;
            None
        };
        let Ok(pressure) = self
            .privacy
            .data_pressure_scoped(&modules, &owned, asserted)
            .await
        else {
            return Ok(vec![PurgeBlocker::SafeguardsUnavailable]);
        };
        let mut out = Vec::new();
        if pressure.open_requests > 0 {
            out.push(PurgeBlocker::OpenPrivacyRequest {
                count: pressure.open_requests,
            });
        }
        if pressure.holds > 0 {
            out.push(PurgeBlocker::LegalHold {
                count: pressure.holds,
            });
        }
        out.extend(
            pressure
                .waiting
                .into_iter()
                .map(|(store, count)| PurgeBlocker::PendingExternalDeletion { store, count }),
        );
        Ok(out)
    }
}

/// The caller's plugin preferences over identity, which owns a person's data (PL2, D2).
struct IdentityPrefs {
    identity: wrapt_identity::Identity,
}

/// The token side of the service tier (PL8): identity's plugin accounts.
struct IdentityServiceTier {
    identity: wrapt_identity::Identity,
}

fn service_identity_error(e: &wrapt_identity::IdentityError) -> PluginsError {
    use wrapt_identity::IdentityError as E;
    match e {
        E::Authz(_) => PluginsError::Forbidden,
        E::NotFound => PluginsError::NotFound,
        E::Invalid(msg) => PluginsError::Invalid(vec![wrapt_core::FieldError::new(
            "/permissions",
            "invalid",
            *msg,
        )]),
        E::Db(wrapt_db::DbError::Unavailable { .. }) => PluginsError::Unavailable,
        other => {
            tracing::error!(error = %other, "plugin account failure");
            PluginsError::Internal
        }
    }
}

fn identity_spec(
    spec: &ServiceAccountSpec,
) -> Result<wrapt_identity::PluginAccountSpec, PluginsError> {
    let bad = |what: &str, value: &str| {
        PluginsError::Invalid(vec![wrapt_core::FieldError::new(
            "/permissions",
            "invalid",
            format!("{what} {value:?} is not a known {what}."),
        )])
    };
    Ok(wrapt_identity::PluginAccountSpec {
        plugin_id: spec.plugin_id.clone(),
        scopes: spec
            .scopes
            .iter()
            .map(|s| s.parse().map_err(|_| bad("scope", s)))
            .collect::<Result<_, _>>()?,
        data_classes: spec
            .data_classes
            .iter()
            .map(|c| c.parse().map_err(|_| bad("data class", c)))
            .collect::<Result<_, _>>()?,
        projects: spec.projects.clone(),
    })
}

#[async_trait]
impl ServiceIdentity for IdentityServiceTier {
    async fn create(
        &self,
        cx: &Ctx,
        spec: &ServiceAccountSpec,
    ) -> Result<MintedAccount, PluginsError> {
        let made = self
            .identity
            .plugin_accounts()
            .create(cx, &identity_spec(spec)?)
            .await
            .map_err(|e| service_identity_error(&e))?;
        Ok(MintedAccount {
            account_id: made.account_id,
            token: made.token,
            token_prefix: made.token_prefix,
            expires_at: made.expires_at,
        })
    }

    async fn renarrow(
        &self,
        cx: &Ctx,
        account_id: uuid::Uuid,
        spec: &ServiceAccountSpec,
    ) -> Result<(), PluginsError> {
        self.identity
            .plugin_accounts()
            .renarrow(cx, account_id, &identity_spec(spec)?)
            .await
            .map_err(|e| service_identity_error(&e))
    }

    async fn revoke(&self, cx: &Ctx, account_id: uuid::Uuid) -> Result<(), PluginsError> {
        self.identity
            .plugin_accounts()
            .revoke(cx, account_id)
            .await
            .map_err(|e| service_identity_error(&e))
    }
}

/// The secrets side of the service tier (PL8): a plugin's webhook signing secret is sealed with
/// the integrations vault's envelope encryption (ADR-0015, ADR-0018) under a label of its own,
/// bound to the plugin id; the sealed form is JSON of hex strings.
struct IntegrationsVault {
    integrations: wrapt_integrations::Integrations,
}

const SIGNING_LABEL: &str = "plugins.service_signing_secret";

/// A stable id for the plugin, the vault's binding of the secret to it.
fn vault_id(plugin_id: &str) -> uuid::Uuid {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(plugin_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    uuid::Uuid::from_bytes(bytes)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

fn vault_error(e: &wrapt_integrations::CoreError) -> PluginsError {
    match e {
        wrapt_integrations::CoreError::KeyMissing => PluginsError::Unavailable,
        other => {
            tracing::error!(error = %other, "the plugin signing secret vault failed");
            PluginsError::Internal
        }
    }
}

#[async_trait]
impl ServiceVault for IntegrationsVault {
    async fn seal(&self, plugin_id: &str, secret: &str) -> Result<String, PluginsError> {
        let sealed = self
            .integrations
            .credentials()
            .seal_aux(SIGNING_LABEL, vault_id(plugin_id), secret)
            .await
            .map_err(|e| vault_error(&e))?;
        Ok(serde_json::json!({
            "c": hex(&sealed.ciphertext),
            "n": hex(&sealed.nonce),
            "w": hex(&sealed.wrapped_dek),
            "k": sealed.key_ref,
            "v": sealed.enc_version,
        })
        .to_string())
    }

    async fn open(&self, plugin_id: &str, sealed: &str) -> Result<String, PluginsError> {
        use secrecy::ExposeSecret as _;
        let v: serde_json::Value =
            serde_json::from_str(sealed).map_err(|_| PluginsError::Internal)?;
        let field = |name: &str| v[name].as_str().and_then(unhex);
        let (Some(ciphertext), Some(nonce), Some(wrapped_dek), Some(key_ref), Some(version)) = (
            field("c"),
            field("n"),
            field("w"),
            v["k"].as_str(),
            v["v"].as_i64(),
        ) else {
            return Err(PluginsError::Internal);
        };
        let sealed = wrapt_integrations::crypto::Sealed {
            ciphertext,
            nonce,
            wrapped_dek,
            key_ref: key_ref.to_owned(),
            enc_version: i32::try_from(version).map_err(|_| PluginsError::Internal)?,
        };
        let secret = self
            .integrations
            .credentials()
            .open_aux(
                SIGNING_LABEL,
                vault_id(plugin_id),
                &sealed,
                "plugin_webhook_signing",
            )
            .await
            .map_err(|e| vault_error(&e))?;
        Ok(secret.expose_secret().to_owned())
    }
}

fn pref_error(e: &wrapt_identity::IdentityError) -> PluginsError {
    use wrapt_identity::IdentityError as E;
    match e {
        E::Invalid(msg) => {
            PluginsError::Invalid(vec![wrapt_core::FieldError::new("/value", "invalid", *msg)])
        }
        E::Db(wrapt_db::DbError::Unavailable { .. }) => PluginsError::Unavailable,
        other => {
            tracing::error!(error = %other, "plugin preferences failure");
            PluginsError::Internal
        }
    }
}

fn pref_view(p: wrapt_identity::PluginPref) -> PluginPref {
    PluginPref {
        key: p.key,
        value: p.value,
        updated_at: p.updated_at,
    }
}

#[async_trait]
impl PluginPrefsStore for IdentityPrefs {
    async fn list(&self, cx: &Ctx, plugin: &str) -> Result<Vec<PluginPref>, PluginsError> {
        let rows = self
            .identity
            .plugin_prefs_list(cx, plugin)
            .await
            .map_err(|e| pref_error(&e))?;
        Ok(rows.into_iter().map(pref_view).collect())
    }

    async fn put(
        &self,
        cx: &Ctx,
        plugin: &str,
        key: &str,
        value: serde_json::Value,
    ) -> Result<PluginPref, PluginsError> {
        self.identity
            .plugin_pref_put(cx, plugin, key, value)
            .await
            .map(pref_view)
            .map_err(|e| pref_error(&e))
    }

    async fn delete(&self, cx: &Ctx, plugin: &str, key: &str) -> Result<(), PluginsError> {
        self.identity
            .plugin_pref_delete(cx, plugin, key)
            .await
            .map(|_| ())
            .map_err(|e| pref_error(&e))
    }
}

/// The version a plugin's `compat.wrapt` is compared with: the one of the release (`[release]
/// version`, which the archives and the images carry and the server reports). A build without one
/// (`dev`) counts as the version in `Cargo.toml`. `Compat::fits_wrapt` has the rule for a test
/// version such as `0.2.0-rc.1`.
pub(crate) fn core_version(release: &str) -> semver::Version {
    semver::Version::parse(release)
        .or_else(|_| semver::Version::parse(env!("CARGO_PKG_VERSION")))
        .unwrap_or_else(|_| semver::Version::new(0, 0, 0))
}

/// Builds the service over the database and the first-party catalog, with the purge handler
/// registry modules register into.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build(
    db: &Db,
    privacy: &wrapt_privacy::Privacy,
    identity: &wrapt_identity::Identity,
    integrations: &wrapt_integrations::Integrations,
    gate: &crate::plugin_gate::PluginGate,
    policy: SettingsPolicy,
    content_steps: &Arc<ContentSteps>,
    official: Option<OfficialMarketplace>,
) -> Result<(Plugins, PluginPurges), BuildError> {
    let catalog = PluginCatalog::from_manifest_texts(MANIFESTS.iter().copied())
        .map_err(|e| BuildError::Registration {
            problems: vec![format!("a first-party plugin manifest is invalid: {e}")],
        })?
        .with_absent(crate::absent::ids());
    let official = official
        .map_or_else(wrapt_plugins::official_marketplace, Ok)
        .map_err(|e| BuildError::Registration { problems: vec![e] })?;
    let purges = PluginPurges::default();
    let plugins = Plugins::new(PluginsDeps {
        db: db.clone(),
        catalog,
        official,
        safeguards: Arc::new(PrivacySafeguards {
            privacy: privacy.clone(),
            gate: gate.clone(),
            #[cfg(feature = "bundled-plugins")]
            directory: Arc::new(wrapt_directory::DirectoryReader::new(db.clone())),
        }),
        purges: purges.clone(),
        prefs: Arc::new(IdentityPrefs {
            identity: identity.clone(),
        }),
        policy: Arc::new(policy),
        on_change: Some(gate.on_change()),
        service: Some(ServiceTierDeps {
            identity: Arc::new(IdentityServiceTier {
                identity: identity.clone(),
            }),
            vault: Arc::new(IntegrationsVault {
                integrations: integrations.clone(),
            }),
        }),
        template_validator: Some(Arc::new(LoopsTemplateValidator)),
        sinks: vec![Arc::new(LoopsTemplateSink), content_steps.clone()],
        core: core_inputs(),
    });
    #[cfg(feature = "bundled-plugins")]
    plugins.bind_purge_previews(crate::modules::directory::purge::previews(db));
    Ok((plugins, purges))
}

/// The providers the first-party connector plugins offer: the `legacy_module` of every manifest
/// of kind `connector` (a harness credential naming another provider is unmet).
pub(crate) fn connector_providers() -> Vec<String> {
    MANIFESTS
        .iter()
        .filter_map(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .filter(|v| v["plugin"]["kind"] == "connector")
        .filter_map(|v| v["native"]["legacy_module"].as_str().map(str::to_owned))
        .collect()
}

/// What the core owns, so a harness piece with the same id or name is dropped (PL6): the thread
/// provisioning steps (the keys, and their hyphenated form a manifest id can take), the
/// first-run checklist items and the image's skills. The core owns no credential id (OS7d-1).
fn core_inputs() -> wrapt_plugins_api::CoreInputs {
    let step_ids = wrapt_threads_api::internal::step_keys::ALL
        .iter()
        .flat_map(|k| [(*k).to_owned(), k.replace('_', "-")])
        .collect();
    wrapt_plugins_api::CoreInputs {
        step_ids,
        credential_ids: Vec::new(),
        onboarding_ids: wrapt_shell::onboarding_steps()
            .iter()
            .map(|s| s.id.to_owned())
            .collect(),
        skill_names: wrapt_threads::builtin_skill_names().into_iter().collect(),
        satisfied_providers: connector_providers(),
    }
}

/// The Loops rules for a plugin's loop templates, run by the installer before it publishes.
struct LoopsTemplateValidator;

impl TemplateValidator for LoopsTemplateValidator {
    fn validate(&self, source: &str) -> Result<(), String> {
        wrapt_loops::check_template(source).map_err(|e| e.to_string())
    }

    fn validate_all(&self, sources: &[String]) -> Result<(), String> {
        wrapt_loops::check_plugin_templates(sources).map_err(|e| e.to_string())
    }
}

/// Registers a plugin's loop templates with Loops while the plugin is enabled and unregisters
/// them otherwise.
struct LoopsTemplateSink;

impl ContentSink for LoopsTemplateSink {
    fn on_change(&self, plugin_id: &str, bundle: Option<&ContentBundle>) {
        let sources: Vec<String> = bundle
            .map(|b| {
                b.pieces
                    .loop_templates
                    .iter()
                    .map(|t| t.source.clone())
                    .collect()
            })
            .unwrap_or_default();
        if let Err(e) = wrapt_loops::register_plugin_templates(plugin_id, &sources) {
            // The installer validated them; a failure here is a rule change between versions.
            tracing::error!(plugin = plugin_id, error = %e, "a plugin's loop templates were not registered");
            wrapt_loops::unregister_plugin_templates(plugin_id);
        }
    }
}

/// The runtime onboarding steps of the enabled content plugins: a [`ContentSink`] keeps them in
/// memory and the first-run checklist reads them as a [`StepSource`].
#[derive(Default)]
pub struct ContentSteps {
    by_plugin: std::sync::RwLock<std::collections::BTreeMap<String, Vec<StepSpec>>>,
}

impl ContentSteps {
    /// The steps a bundle's harness block declares (`onboarding[]`): `connection` items need a
    /// `provider`; an item that cannot be judged is left out.
    fn specs(bundle: &ContentBundle) -> Vec<StepSpec> {
        let Some(items) = bundle
            .pieces
            .harness
            .as_ref()
            .and_then(|h| h.get("onboarding"))
            .and_then(|o| o.as_array())
        else {
            return Vec::new();
        };
        let text =
            |v: &serde_json::Value, k: &str| v.get(k).and_then(|x| x.as_str()).map(str::to_owned);
        items
            .iter()
            .filter_map(|item| {
                let id = text(item, "id")?;
                let kind = match text(item, "kind")?.as_str() {
                    "connection" => StepSpecKind::Connection {
                        provider: text(item, "provider")?,
                    },
                    "self_report" => StepSpecKind::SelfReport,
                    _ => return None,
                };
                Some(StepSpec {
                    plugin: bundle.plugin_id.clone(),
                    title: text(item, "title").unwrap_or_else(|| id.clone()),
                    description: text(item, "description").unwrap_or_default(),
                    id,
                    kind,
                    action_label: text(item, "action_label"),
                    hint: text(item, "hint"),
                    waits_for: text(item, "waits_for"),
                    icon: text(item, "icon"),
                })
            })
            .collect()
    }
}

impl ContentSink for ContentSteps {
    fn on_change(&self, plugin_id: &str, bundle: Option<&ContentBundle>) {
        let mut map = self
            .by_plugin
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match bundle.map(Self::specs).filter(|s| !s.is_empty()) {
            Some(specs) => {
                map.insert(plugin_id.to_owned(), specs);
            }
            None => {
                map.remove(plugin_id);
            }
        }
    }
}

impl StepSource for ContentSteps {
    fn dynamic_steps(&self) -> Vec<StepSpec> {
        self.by_plugin
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .flatten()
            .cloned()
            .collect()
    }

    /// Meetings reads the calendar and the Granola notes; nothing of the core does.
    fn leaves_out(&self, id: &str) -> bool {
        ["google", "granola"].contains(&id) && crate::absent::is_module("meetings")
    }
}

impl Platform {
    /// Rebuilds what the content sinks hold from the registry: at start-up the in-memory loop
    /// templates and onboarding steps are empty while content plugins are already enabled. Safe
    /// to repeat; a registry failure is logged and leaves things as they were.
    pub async fn sync_content(&self) {
        let cx = Ctx::system("plugins", self.clock.clone());
        let bundles = match self.plugins.bundles(&cx, &ContentFilter::default()).await {
            Ok(b) => b,
            Err(error) => {
                tracing::warn!(%error, "the plugin content could not be read at start-up");
                return;
            }
        };
        for sink in [
            &LoopsTemplateSink as &dyn ContentSink,
            self.content_steps.as_ref(),
        ] {
            for b in &bundles {
                sink.on_change(&b.plugin_id, Some(b));
            }
        }
    }
}

/// Which plugin owns each module namespace: `(legacy module, plugin id)` from the manifests, plus
/// the shell's own namespaces. The gate maps a registration's origin or its name's first segment
/// through it (ADR-0115 section 7); the manifest tests prove every name is owned by exactly one
/// plugin or is a platform name.
pub(crate) fn namespace_owners() -> Vec<(String, String)> {
    let mut out = Vec::new();
    for text in MANIFESTS {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(text) else {
            continue;
        };
        let id = v["plugin"]["id"].as_str().unwrap_or_default().to_owned();
        if let Some(module) = v["native"]["legacy_module"].as_str() {
            out.push((module.to_owned(), id.clone()));
        }
        if id == "shell" {
            for extra in ["inbox", "comments", "review"] {
                out.push((extra.to_owned(), id.clone()));
            }
        }
    }
    out
}

/// The ids of the first-party plugins that are opt-in (`plugin.opt_in`, CM6a D11): not installed
/// by default, so the gate treats them as inactive until a state row exists.
pub(crate) fn opt_in_plugins() -> Vec<String> {
    MANIFESTS
        .iter()
        .filter_map(|text| serde_json::from_str::<serde_json::Value>(text).ok())
        .filter(|v| v["plugin"]["opt_in"].as_bool() == Some(true))
        .filter_map(|v| v["plugin"]["id"].as_str().map(str::to_owned))
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use serde_json::json;

    use super::*;

    #[test]
    fn a_plugins_range_is_compared_with_the_version_of_the_release() {
        let fits = |range: &str, release: &str| {
            wrapt_plugin_sdk::manifest::Compat {
                wrapt: semver::VersionReq::parse(range).unwrap(),
                plugin_api: "1".to_owned(),
            }
            .fits_wrapt(&core_version(release))
        };
        assert!(fits(">=0.7, <0.8", "0.7.2"));
        assert!(!fits(">=0.7, <0.8", "0.8.0"));
        assert!(!fits(">=0.7, <0.8", "0.6.9"));
        // A test version is judged like the version it is made for.
        assert!(fits(">=0.7, <0.8", "0.7.0-rc.1"));
        assert!(!fits(">=0.7, <0.8", "0.8.0-rc.1"));
        // A range that names a test version of this release means exactly that.
        assert!(fits("=0.7.0-rc.1", "0.7.0-rc.1"));
        assert!(!fits(">=0.7.0-rc.2, <0.8.0", "0.7.0-rc.1"));
        assert!(fits(">=0.7.0-rc.2, <0.8.0", "0.7.0-rc.3"));
        assert!(fits(">=0.7.0-rc.2, <0.8.0", "0.7.1-rc.1"));
        // A build that is no release has the version of the source code.
        for unstamped in ["dev", ""] {
            assert_eq!(
                core_version(unstamped).to_string(),
                env!("CARGO_PKG_VERSION"),
                "{unstamped:?}"
            );
        }
    }

    #[test]
    fn the_store_directory_is_read_newest_spelling_first() {
        let from = |pairs: &'static [(&'static str, &'static str)]| {
            move |n: &str| {
                pairs
                    .iter()
                    .find(|(k, _)| *k == n)
                    .map(|(_, v)| (*v).to_owned())
            }
        };
        assert_eq!(
            store_dir_default(from(&[
                ("HARNESS_PLUGINS_STORE_DIR", "/old"),
                ("WRAPT_PLUGINS_STORE_DIR", "/new"),
            ])),
            "/new"
        );
        assert_eq!(
            store_dir_default(from(&[("HARNESS_PLUGINS_STORE_DIR", "/old")])),
            "/old"
        );
        assert_eq!(
            store_dir_default(from(&[("WRAPT_PLUGINS_STORE_DIR", " ")])),
            wrapt_plugins::DEFAULT_STORE_DIR
        );
    }

    /// Whoever sets the variable wants a server that contacts nobody.
    #[test]
    fn the_daily_check_is_on_unless_the_environment_says_otherwise() {
        let on = |value: Option<&str>| check_updates_default(|_| value.map(str::to_owned));
        for value in [None, Some(""), Some("true"), Some(" On "), Some("1")] {
            assert!(on(value), "{value:?}");
        }
        for value in ["false", "0", "off", "no", "False ", "nope"] {
            assert!(!on(Some(value)), "{value:?}");
        }
        let asked = std::cell::RefCell::new(Vec::new());
        check_updates_default(|name| {
            asked.borrow_mut().push(name.to_owned());
            None
        });
        assert_eq!(asked.into_inner(), ["WRAPT_PLUGINS_CHECK_UPDATES"]);
    }

    #[test]
    fn the_marketplace_settings_default_as_the_plan_says() {
        let specs = settings();
        let default = |key: &str| {
            specs
                .iter()
                .find(|s| s.key() == key)
                .unwrap_or_else(|| panic!("{key} is registered"))
                .default_json()
                .clone()
        };
        // D5: local sources are refused unless the admin turns them on.
        assert_eq!(default("plugins.allow_local_sources"), json!(false));
        // D6: a local run stores content under var/plugins.
        assert_eq!(default("plugins.store_dir"), json!("var/plugins"));
        // D7: an upgrade without new permissions still needs approval unless the admin opts in.
        assert_eq!(
            default("plugins.auto_approve_unwidened_upgrades"),
            json!(false)
        );
        // The server looks for updates once a day, unless it is told not to.
        assert_eq!(default("plugins.check_updates"), json!(true));
        assert!(specs.iter().all(SettingSpec::admin_only));
    }

    fn harness_with_a_step(item: &serde_json::Value) -> ContentBundle {
        serde_json::from_value(json!({
            "plugin_id": "acme-harness",
            "version": "1.0.0",
            "sha256": "0".repeat(64),
            "kind": "harness",
            "state": "enabled",
            "shadowed": false,
            "pieces": {
                "skills": [],
                "tokens": [],
                "agent_config": [],
                "settings": null,
                "hooks": [],
                "mcp_servers": [],
                "templates": [],
                "loop_templates": [],
                "harness": {"onboarding": [item]},
            },
            "dropped": [],
            "unmet": [],
        }))
        .unwrap()
    }

    #[test]
    fn the_step_specs_read_the_optional_checklist_copy() {
        let mut item = json!({
            "id": "acme",
            "title": "Add your Acme key",
            "kind": "connection",
            "provider": "acme",
            "required": true,
            "action_label": "Add your key",
            "hint": "You enter the base URL and a key.",
            "waits_for": "google",
            "icon": "key",
        });
        let full = &ContentSteps::specs(&harness_with_a_step(&item))[0];
        assert_eq!(full.action_label.as_deref(), Some("Add your key"));
        assert_eq!(
            full.hint.as_deref(),
            Some("You enter the base URL and a key.")
        );
        assert_eq!(full.waits_for.as_deref(), Some("google"));
        assert_eq!(full.icon.as_deref(), Some("key"));
        // An item without the keys leaves them empty.
        for key in ["action_label", "hint", "waits_for", "icon"] {
            item.as_object_mut().unwrap().remove(key);
        }
        let bare = &ContentSteps::specs(&harness_with_a_step(&item))[0];
        assert_eq!(
            (&bare.action_label, &bare.hint, &bare.waits_for, &bare.icon),
            (&None, &None, &None, &None)
        );
    }

    #[test]
    fn the_core_inputs_name_no_connector_or_credential_of_a_vendor() {
        // The core owns no credential id, and the providers an installed connector
        // satisfies come from the connector manifests, not from a name in this file.
        let core = core_inputs();
        assert!(core.credential_ids.is_empty(), "{:?}", core.credential_ids);
        assert!(core.onboarding_ids.iter().any(|id| id == "google"));
        assert_eq!(core.satisfied_providers, connector_providers());
        assert_eq!(
            core.satisfied_providers.is_empty(),
            !cfg!(feature = "bundled-plugins"),
            "only our own connector plugins offer providers"
        );
    }
}

/// The jobs of the service tier.
#[derive(Clone, Copy)]
enum ServiceJob {
    /// `plugins.check_health`: every minute, calls each enabled service plugin's health path.
    CheckHealth,
    /// `plugins.deliver_webhooks`: every minute, attempts the deliveries that are due (the eager
    /// task covers the common case; this one retries and recovers).
    DeliverWebhooks,
    /// `plugins.sweep_webhook_deliveries`: daily, deletes deliveries settled over 30 days ago.
    SweepDeliveries,
    /// `plugins.check_updates`: every hour, reads the marketplaces whose day is over.
    CheckUpdates,
}

impl ServiceJob {
    const fn kind(self) -> &'static str {
        match self {
            Self::CheckHealth => "plugins.check_health",
            Self::DeliverWebhooks => "plugins.deliver_webhooks",
            Self::SweepDeliveries => "plugins.sweep_webhook_deliveries",
            Self::CheckUpdates => "plugins.check_updates",
        }
    }
}

struct ServiceJobHandler {
    plugins: Plugins,
    job: ServiceJob,
}

impl wrapt_jobs::JobHandler for ServiceJobHandler {
    fn run<'a>(
        &'a self,
        job: &'a wrapt_jobs::JobCtx,
    ) -> futures_core::future::BoxFuture<'a, Result<(), wrapt_jobs::JobError>> {
        Box::pin(async move {
            let cx = job.cx();
            let result = match self.job {
                ServiceJob::CheckHealth => self.plugins.check_health(cx).await.map(|_| ()),
                ServiceJob::DeliverWebhooks => self.plugins.deliver_due(cx).await.map(|_| ()),
                ServiceJob::SweepDeliveries => self.plugins.sweep_deliveries(cx).await.map(|_| ()),
                ServiceJob::CheckUpdates => self.plugins.check_updates(cx).await.map(|_| ()),
            };
            result.map_err(|e| wrapt_jobs::JobError::retryable(e.to_string()))
        })
    }
}

fn service_job(
    plugins: &Plugins,
    job: ServiceJob,
) -> (wrapt_jobs::JobSpec, Arc<dyn wrapt_jobs::JobHandler>) {
    (
        wrapt_jobs::JobSpec {
            kind: job.kind(),
            queue: match job {
                ServiceJob::DeliverWebhooks => "webhooks",
                ServiceJob::CheckHealth
                | ServiceJob::SweepDeliveries
                | ServiceJob::CheckUpdates => "maintenance",
            },
            max_attempts: 3,
            timeout: std::time::Duration::from_secs(match job {
                ServiceJob::SweepDeliveries => 300,
                // Git gets up to two minutes for each marketplace.
                ServiceJob::CheckUpdates => 600,
                ServiceJob::CheckHealth | ServiceJob::DeliverWebhooks => 120,
            }),
            critical: false,
        },
        Arc::new(ServiceJobHandler {
            plugins: plugins.clone(),
            job,
        }),
    )
}

fn service_schedule(job: ServiceJob, cron: &'static str) -> wrapt_jobs::StaticSchedule {
    wrapt_jobs::StaticSchedule {
        name: job.kind(),
        cron,
        timezone: "UTC",
        kind: job.kind(),
        args: serde_json::json!({}),
        queue: None,
        misfire: wrapt_jobs::Misfire::Skip,
        overlap: wrapt_jobs::Overlap::Skip,
    }
}

/// Judges what a plugin may be told about (PL8 A7): the plugin's principal as it is now (its
/// approved scopes, classes and projects, the agent ceiling) against the **current** ACL of the
/// event's object. An object that no longer exists (a deleted entity, an event that has no graph
/// entity such as a plugin event) falls back to the event's own ACL snapshot, judged by the same
/// predicate the realtime feed uses.
struct GraphWebhookAccess {
    db: Db,
    graph: wrapt_graph::Graph,
    identity: wrapt_identity::Identity,
    clock: Arc<dyn wrapt_core::time::Clock>,
}

/// A module name as a `&'static str` for the predicate (a bounded set: module names of event
/// types; each distinct name is kept once).
fn intern(name: &str) -> &'static str {
    use std::collections::HashMap;
    use std::sync::{Mutex, OnceLock};
    static NAMES: OnceLock<Mutex<HashMap<String, &'static str>>> = OnceLock::new();
    let mut names = NAMES
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = names.get(name) {
        return found;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    names.insert(name.to_owned(), leaked);
    leaked
}

#[async_trait]
impl wrapt_plugins::WebhookAccess for GraphWebhookAccess {
    async fn may_receive(
        &self,
        grant: &ServiceAccountSpec,
        event: &wrapt_events::Event,
    ) -> Result<bool, PluginsError> {
        use wrapt_realtime::{VisInputs, can_see_content};
        let principal = self
            .identity
            .plugin_accounts()
            .principal_for(&identity_spec(grant)?)
            .await
            .map_err(|e| service_identity_error(&e))?;
        let cx = Ctx::system("plugins.webhooks", self.clock.clone());
        let unavailable = |e: &dyn std::fmt::Display| {
            tracing::warn!(error = %e, "the ACL of a webhook event could not be read");
            PluginsError::Unavailable
        };
        let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_graph::SCHEMA, &cx)
            .await
            .map_err(|e| unavailable(&e))?;
        let found = self
            .graph
            .entity_acl_any(&mut tx, &[event.subject.id])
            .await;
        let _ = tx.rollback().await;
        let found = found.map_err(|e| unavailable(&e))?;
        let live = found.get(&event.subject.id).filter(|e| {
            matches!(
                e.state,
                wrapt_graph::EntityState::Active | wrapt_graph::EntityState::Archived
            )
        });
        let (acl, module) = live.map_or_else(
            || {
                (
                    event.acl.clone(),
                    intern(event.event_type.split('.').next().unwrap_or_default()),
                )
            },
            |entity| (entity.snapshot(), intern(&entity.module)),
        );
        let mut inputs = VisInputs::new(acl, module).with_id(event.subject.id);
        // A plugin event or a registry event has no module a token's scopes could name.
        if event.event_type.starts_with("plugins.") {
            inputs = inputs.as_registry();
        }
        Ok(can_see_content(&principal, &inputs))
    }
}

/// The real authorization of a webhook delivery (PL8 A7): the plugin's principal against the
/// current ACL of the event's object, as [`bind_service_runtime`] binds it. Public so the app
/// tests can judge events with it directly.
#[must_use]
pub fn graph_webhook_access(
    db: &Db,
    graph: &wrapt_graph::Graph,
    identity: &wrapt_identity::Identity,
    clock: Arc<dyn wrapt_core::time::Clock>,
) -> Arc<dyn wrapt_plugins::WebhookAccess> {
    Arc::new(GraphWebhookAccess {
        db: db.clone(),
        graph: graph.clone(),
        identity: identity.clone(),
        clock,
    })
}

/// Binds what the service tier needs once the events registry, the graph and identity exist: the
/// webhook delivery authorization and the events handle (PL8 T5, T6).
pub(crate) fn bind_service_runtime(
    plugins: &Plugins,
    events: &wrapt_events::Events,
    graph: &wrapt_graph::Graph,
    identity: &wrapt_identity::Identity,
    db: &Db,
    clock: Arc<dyn wrapt_core::time::Clock>,
    mode: wrapt_relocation::mode::ModeWatcher,
) {
    plugins.bind_service_runtime(
        wrapt_plugins::ServiceRuntime::new(
            events.clone(),
            graph_webhook_access(db, graph, identity, clock),
            true,
        )
        // An eager delivery task starts only while the instance is not moving and is counted for
        // its life; the scheduled sweep delivers later (OV4f D2 step 5).
        .with_delivery_gate(Arc::new(move || {
            mode.admit()
                .ok()
                .map(|guard| Box::new(guard) as wrapt_plugins::DeliveryHold)
        })),
    );
}
