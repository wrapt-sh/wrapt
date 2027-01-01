//! The app's side of the move target (OV4f Group D, plan D3 and D8): what this server says about
//! itself in `hello` ([`TargetHostImpl`]), the staged parts in the `<prefix>-move` bucket
//! ([`ObjectPartStore`]), the seams Group D2 and the tests replace ([`MoveHooks`]) and the
//! construction of the protocol services ([`services_for`], [`runtime_services`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_db::migrate::MigrationPlan;
use wrapt_files::ObjectStore;
use wrapt_identity::{CredentialSource, Identity, Preset, ProviderKind};
use wrapt_relocation::crypto::Sealer;
use wrapt_relocation::protocol::{TargetParts, TargetServices};
use wrapt_relocation::target::{
    DiscardHooks, Freshness, IssuedLink, NoEmpty, NoReexec, PartStore, RecordingRestore, Reexec,
    RestorePipeline, SetupTokenRef, TargetHost,
};
use wrapt_relocation_api::protocol::{
    ComputerV1, FileProviderV1, RunnerLinksV1, SignInSettingsV1, TargetFactsV1,
};

use super::storage::{StorageInventory, move_bucket};
use crate::App;
use crate::wiring::Platform;

/// How long staged parts live at most in the move bucket's lifecycle: the longest a receive is
/// kept (35 days after a commit, plan D12).
const PARTS_EXPIRE_DAYS: u32 = 35;

/// The seams of the target side. The defaults ask for no restart, record the restore call and
/// empty nothing; the server installs a restart signal, Group D2 the restore and the emptying.
#[derive(Clone)]
pub struct MoveHooks {
    /// The restart into the next server mode (plan D8).
    pub reexec: Arc<dyn Reexec>,
    /// The restore pipeline `:finish` starts.
    pub restore: Arc<dyn RestorePipeline>,
    /// The emptying a discard performs.
    pub discard: Arc<dyn DiscardHooks>,
    /// How the source reaches the target (HTTP; tests answer in process).
    pub transports: Arc<dyn wrapt_relocation::client::TransportFactory>,
    /// The pace of the source's steps (production defaults; tests shorten the waits).
    pub tuning: super::source::SourceTuning,
    /// How the job that settles servers resolves names and checks that a server answers (OV4g;
    /// tests answer in process).
    pub servers: super::servers::ServerHooks,
    /// The connection of the computer a move goes to, for the way back (OV4g plan D8): the
    /// reverse route attaches it and the move's transports send over it.
    pub reverse: Arc<wrapt_relocation::reverse::ReverseHub>,
    /// Wakes the dialer task of a computer when the setup entry starts a dial.
    pub dial_kick: Arc<wrapt_relocation::reverse::DialKick>,
    /// The pace of a computer's dialer (production defaults; tests shorten the waits).
    pub dial: wrapt_relocation::reverse::DialTuning,
    /// A seam for tests: a server whose public origin is a loopback address may still wait for a
    /// computer (production refuses, since nothing can dial a loopback address).
    pub allow_loopback_source: bool,
    /// What the `Via::Link` transport needs from the platform (OV4g2): bound once the platform
    /// exists.
    pub link: Arc<super::paired::LinkBinding>,
}

impl MoveHooks {
    /// The hooks with the move's transports sending the way back over [`reverse`](Self::reverse):
    /// `Via::Reverse` goes over the computer's connection, everything else over `transports`.
    #[must_use]
    pub fn with_reverse_transports(mut self) -> Self {
        self.transports = Arc::new(wrapt_relocation::reverse::ReverseTransports::new(
            self.transports,
            self.reverse.clone(),
        ));
        self
    }
}

impl MoveHooks {
    /// The hooks with `Via::Link` going over the paired machine's agent channel (OV4g2 plan D5);
    /// wrap after [`with_reverse_transports`](Self::with_reverse_transports).
    #[must_use]
    pub fn with_link_transports(mut self) -> Self {
        self.transports = Arc::new(super::paired::LinkTransports::new(
            self.transports,
            self.link.clone(),
        ));
        self
    }
}

impl Default for MoveHooks {
    fn default() -> Self {
        Self {
            reexec: Arc::new(NoReexec),
            restore: Arc::new(RecordingRestore::default()),
            discard: Arc::new(NoEmpty),
            transports: Arc::new(wrapt_relocation::client::HttpTransports::default()),
            tuning: super::source::SourceTuning::default(),
            servers: super::servers::ServerHooks::default(),
            reverse: Arc::default(),
            dial_kick: Arc::default(),
            dial: wrapt_relocation::reverse::DialTuning::default(),
            allow_loopback_source: false,
            link: Arc::default(),
        }
    }
}

impl std::fmt::Debug for MoveHooks {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MoveHooks").finish_non_exhaustive()
    }
}

/// The highest embedded migration version of each schema of `plan`.
#[must_use]
pub fn embedded_max(plan: &MigrationPlan) -> BTreeMap<String, i64> {
    wrapt_db::relocation::embedded_versions(plan)
        .into_iter()
        .filter_map(|(schema, list)| Some((schema, list.iter().map(|m| m.version).max()?)))
        .collect()
}

/// The target facts of `identity`: its file-configured providers and sign-in settings, at the
/// configuration level (plan D7). Never a secret.
///
/// # Errors
/// A message without personal data.
pub async fn target_facts(identity: &Identity) -> Result<TargetFactsV1, String> {
    let providers = identity
        .effective_providers()
        .await
        .map_err(|e| e.to_string())?;
    let mut file_providers = Vec::new();
    let mut password = identity.config().password.enabled;
    let mut magic_link = false;
    for p in &providers {
        match p.kind {
            ProviderKind::Oidc if p.credential_source == CredentialSource::Config && p.enabled => {
                file_providers.push(FileProviderV1 {
                    kind: if p.preset == Some(Preset::Google) {
                        "google".to_owned()
                    } else {
                        "oidc".to_owned()
                    },
                    slug: p.slug.clone(),
                    issuer: p.issuer_url.clone().unwrap_or_default(),
                    client_id: p.client_id.clone().unwrap_or_default(),
                });
            }
            ProviderKind::Password => password = p.enabled,
            ProviderKind::MagicLink => magic_link = p.enabled,
            ProviderKind::Oidc | ProviderKind::Passkey => {}
        }
    }
    Ok(TargetFactsV1 {
        file_providers,
        sign_in: SignInSettingsV1 {
            password,
            passkey: identity.config().passkey.enabled,
            magic_link,
        },
        runner_links: None,
        computer: None,
    })
}

/// What this server says about itself to a move source.
pub struct TargetHostImpl {
    /// The identity handle (setup tokens, providers, the origin).
    pub identity: Identity,
    /// The files store.
    pub store: Arc<dyn ObjectStore>,
    /// Every namespace the services registered.
    pub inventory: StorageInventory,
    /// `[release] version`.
    pub release: String,
    /// `files.bucket_prefix`.
    pub bucket_prefix: String,
    /// The embedded migrations' highest versions.
    pub embedded: BTreeMap<String, i64>,
    /// The database (audit rows).
    pub db: Db,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The way runners work with this server (OV4g), from its configuration.
    pub runner_links: RunnerLinksV1,
    /// Where it keeps plugins.
    pub plugins_dir: std::path::PathBuf,
    /// Where it keeps files, when that is a folder.
    pub files_dir: Option<std::path::PathBuf>,
    /// Where its database is, when it knows.
    pub database_dir: Option<std::path::PathBuf>,
}

/// The way runners work with a server (OV4g, plan D5): `runner_dials` with `core_url` when
/// `[threads.pairing] core_url` is set and the sandbox listener is configured (the link hub can
/// run and has an address to be dialed at), else `wrapt_dials`: Wrapt dials the machines.
#[must_use]
pub fn runner_links_of(
    core_url: Option<&str>,
    sandbox_listen: Option<std::net::SocketAddr>,
) -> RunnerLinksV1 {
    match (core_url, sandbox_listen) {
        (Some(url), Some(_)) if !url.is_empty() => RunnerLinksV1 {
            direction: RunnerLinksV1::RUNNER_DIALS.to_owned(),
            address: Some(url.trim_end_matches('/').to_owned()),
        },
        _ => RunnerLinksV1 {
            direction: RunnerLinksV1::WRAPT_DIALS.to_owned(),
            address: None,
        },
    }
}

#[async_trait]
impl TargetHost for TargetHostImpl {
    async fn runner_links(&self) -> Option<RunnerLinksV1> {
        Some(self.runner_links.clone())
    }

    async fn computer(&self) -> Option<ComputerV1> {
        let (files, database) = (self.files_dir.as_deref(), self.database_dir.as_deref());
        super::plugins::computer(&self.plugins_dir, files, database)
    }

    fn origin(&self) -> String {
        self.identity
            .config()
            .public_origin
            .as_str()
            .trim_end_matches('/')
            .to_owned()
    }

    fn release(&self) -> String {
        self.release.clone()
    }

    fn bucket_prefix(&self) -> String {
        self.bucket_prefix.clone()
    }

    fn embedded_max(&self, schema: &str) -> Option<i64> {
        self.embedded.get(schema).copied()
    }

    async fn fresh(&self) -> Result<Freshness, String> {
        let instance = self.identity.instance();
        if instance.state().await.map_err(|e| e.to_string())? != wrapt_identity::SetupState::Pending
        {
            return Ok(Freshness::NotFresh(
                "setup is complete on this server".into(),
            ));
        }
        if instance.has_admin().await.map_err(|e| e.to_string())? {
            return Ok(Freshness::NotFresh(
                "an administrator exists on this server".into(),
            ));
        }
        if instance
            .local_mode()
            .await
            .map_err(|e| e.to_string())?
            .is_some()
        {
            return Ok(Freshness::NotFresh(
                "a local owner exists on this server".into(),
            ));
        }
        let cx = Ctx::system("relocation.plugins", self.clock.clone());
        let programs = wrapt_plugins::kept_programs(&self.db, &cx)
            .await
            .map_err(|e| e.to_string())?;
        if !programs.is_empty() {
            return Ok(Freshness::NotFresh(format!(
                "this server already has plugins of its own: {}",
                super::plugins::names(&programs)
            )));
        }
        if self.store.is_available() {
            for bucket in self.inventory.buckets() {
                // A namespace nobody provisioned (AI off, no recordings) holds nothing.
                let objects = match self.store.list_objects(&bucket, "").await {
                    Ok(objects) => objects,
                    Err(wrapt_files::StoreError::NotFound) => Vec::new(),
                    Err(error) => return Err(error.to_string()),
                };
                if !objects.is_empty() {
                    return Ok(Freshness::NotFresh(format!(
                        "the storage namespace {bucket} already holds files"
                    )));
                }
            }
        }
        Ok(Freshness::Fresh)
    }

    async fn setup_tokens(&self) -> Result<Vec<SetupTokenRef>, String> {
        let live = self
            .identity
            .instance()
            .live_token_hashes()
            .await
            .map_err(|e| e.to_string())?;
        Ok(live
            .into_iter()
            .map(|(id, hash)| SetupTokenRef { id, hash })
            .collect())
    }

    async fn consume_setup_token(&self, id: Uuid) -> Result<bool, String> {
        self.identity
            .instance()
            .claim_for_move(id)
            .await
            .map_err(|e| e.to_string())
    }

    async fn facts(&self) -> Result<TargetFactsV1, String> {
        target_facts(&self.identity).await
    }

    async fn issue_move_links(&self, users: &[Uuid]) -> Result<Vec<IssuedLink>, String> {
        let mut out = Vec::with_capacity(users.len());
        for user in users {
            let issued = self
                .identity
                .passwords()
                .issue_move_link(wrapt_core::id::UserId::from_uuid(*user))
                .await
                .map_err(|e| format!("a one-time link could not be issued: {e}"))?;
            out.push(IssuedLink {
                id: issued.id,
                user_id: *user,
                url: issued.link.clone(),
                expires_at: issued.expires_at,
            });
        }
        Ok(out)
    }

    async fn revoke_move_links(&self, ids: &[Uuid]) -> Result<(), String> {
        self.identity
            .passwords()
            .revoke_links(ids)
            .await
            .map(|_| ())
            .map_err(|e| format!("the earlier links could not be revoked: {e}"))
    }

    async fn audit(&self, action: &str, details: serde_json::Value) {
        let cx = Ctx::system("relocation.target", Arc::clone(&self.clock));
        let result = async {
            let mut tx = wrapt_db::Tx::begin(&self.db, wrapt_events::AUDIT_SCHEMA, &cx).await?;
            let mut draft = wrapt_events::AuditDraft::new(
                wrapt_events::AuditCategory::Security,
                action,
                wrapt_events::AuditOutcome::Success,
            )
            .details(details);
            draft.request_id = Some(cx.request_id());
            wrapt_events::audit::record(&mut tx, draft).await?;
            tx.commit().await?;
            Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, action, "move: the audit row could not be written");
        }
    }
}

/// The staged parts, in the `<prefix>-move` bucket of the files store.
pub struct ObjectPartStore {
    store: Arc<dyn ObjectStore>,
    bucket: String,
    ready: tokio::sync::OnceCell<()>,
}

impl ObjectPartStore {
    /// The parts of `bucket_prefix` in `store`.
    #[must_use]
    pub fn new(store: Arc<dyn ObjectStore>, bucket_prefix: &str) -> Self {
        Self {
            store,
            bucket: move_bucket(bucket_prefix),
            ready: tokio::sync::OnceCell::new(),
        }
    }

    async fn bucket(&self) -> Result<&str, String> {
        self.ready
            .get_or_try_init(|| async {
                self.store
                    .ensure_expiring_bucket(&self.bucket, PARTS_EXPIRE_DAYS)
                    .await
                    .map_err(|e| e.to_string())
            })
            .await?;
        Ok(&self.bucket)
    }
}

#[async_trait]
impl PartStore for ObjectPartStore {
    async fn put(&self, key: &str, bytes: Bytes) -> Result<(), String> {
        let bucket = self.bucket().await?;
        self.store
            .put_object(bucket, key, "application/octet-stream", bytes.to_vec())
            .await
            .map_err(|e| e.to_string())
    }

    async fn get(&self, key: &str) -> Result<Option<Bytes>, String> {
        let bucket = self.bucket().await?;
        let Some(head) = self
            .store
            .head(bucket, key)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(None);
        };
        let bytes = self
            .store
            .read_range(bucket, key, 0..head.size)
            .await
            .map_err(|e| e.to_string())?;
        Ok(Some(Bytes::from(bytes)))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, String> {
        if !self.store.is_available() {
            // No store, nothing staged.
            return Ok(Vec::new());
        }
        let bucket = self.bucket().await?;
        self.store
            .list_keys(bucket, prefix)
            .await
            .map_err(|e| e.to_string())
    }

    async fn delete_prefix(&self, prefix: &str) -> Result<u64, String> {
        if !self.store.is_available() {
            return Ok(0);
        }
        let bucket = self.bucket().await?;
        let mut deleted = 0;
        for key in self
            .store
            .list_keys(bucket, prefix)
            .await
            .map_err(|e| e.to_string())?
        {
            deleted += self
                .store
                .delete_all_versions(bucket, &key)
                .await
                .map_err(|e| e.to_string())?;
        }
        Ok(deleted)
    }
}

/// The protocol services of a built app (the normal server mounts the protocol routes with
/// them, plan D8).
#[must_use]
pub fn services_for(app: &App) -> Arc<TargetServices> {
    let platform: &Platform = &app.platform;
    runtime_services(
        platform.db.clone(),
        platform.clock.clone(),
        &platform.relocation,
        &platform.env_name,
        TargetHostImpl {
            identity: platform.identity.clone(),
            store: platform.files.store.clone(),
            inventory: platform.files.inventory.clone(),
            release: platform.release.version.clone(),
            bucket_prefix: platform.files.config.bucket_prefix.clone(),
            embedded: embedded_max(&app.plan),
            db: platform.db.clone(),
            clock: platform.clock.clone(),
            runner_links: runner_links_of(
                platform.threads.pairing.core_url.as_deref(),
                platform.server.sandbox_listen,
            ),
            plugins_dir: platform
                .settings
                .get(&crate::services::plugins::STORE_DIR)
                .into(),
            files_dir: super::space::files_folder(&platform.files.config),
            database_dir: platform.relocation.database_dir.clone(),
        },
        &platform.move_hooks,
    )
}

/// The protocol services over a host, a database and the seams: the seal key is resolved here (a
/// self-hosted server without one refuses to take a move, plan D9).
#[must_use]
pub fn runtime_services(
    db: Db,
    clock: Arc<dyn Clock>,
    relocation: &wrapt_relocation::RelocationConfig,
    env_name: &str,
    host: TargetHostImpl,
    hooks: &MoveHooks,
) -> Arc<TargetServices> {
    let sealer = relocation
        .seal_key_required(env_name)
        .map(Sealer::new)
        .map_err(|e| e.to_string());
    let parts: Arc<dyn PartStore> = Arc::new(ObjectPartStore::new(
        host.store.clone(),
        &host.bucket_prefix,
    ));
    TargetServices::new(TargetParts {
        db,
        clock,
        sealer,
        host: Arc::new(host),
        parts,
        restore: hooks.restore.clone(),
        discard: hooks.discard.clone(),
        reexec: hooks.reexec.clone(),
    })
}
