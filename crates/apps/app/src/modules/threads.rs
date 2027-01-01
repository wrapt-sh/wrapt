//! The root-owned Threads adapter (module author guide §1, plan AG6a G3, G4, G5). Registers the
//! schema, graph prefix, events, settings, registry source, collection, REST routes and the seat
//! pool and queue jobs; later groups add consumers, the internal sandbox routes and the egress
//! directory.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::future::BoxFuture;
use wrapt_config::{LinkDirectionSetting, SeatProbeConfig};
use wrapt_core::Ctx;
use wrapt_core::principal::Principal;
use wrapt_db::Db;
use wrapt_realtime::authorize::{AuthorizeMode, AuthzError};
use wrapt_realtime::{
    ChannelAuthorizer, ChannelTopic, Chunk, CollectionSpec, RealtimeBuilder, StreamError,
    StreamMode, StreamSource,
};
use wrapt_threads::pool::account::{CodexLogin, codex_login, codex_token_expiring};
use wrapt_threads::runner::link::ConsoleTarget;
use wrapt_threads::runner::pairing::LinkDirectionSetting as PairingLinkDirection;
use wrapt_threads::seats::{AccountInfo, AesSeatSecrets, ProbeOutcome, SeatProbe};
use wrapt_threads::stream::StreamSink;
use wrapt_threads::{LateThreads, ThreadsDeps};
use wrapt_threads_api::internal::SeatSecret;
use wrapt_threads_api::{
    BucketProvider, CHANNEL_KIND, CredentialType, DataSource, STREAM_DELTA, STREAM_OUTPUT,
};

use crate::realtime::LateStreams;
use crate::{App, AppBuilder, Platform};

/// The company modules a thread may use (Tasks, Notes, Boards, Campaigns and Outreach today); every
/// thread grant carries the scopes of each of them that is on (plan threads-ux-v2 D4), also when a
/// package of it was installed in a build without it. Campaigns brings a skill of ours, which only
/// a build with Campaigns has.
pub(crate) fn company_modules() -> Vec<DataSource> {
    let mut modules = vec![
        DataSource::Tasks,
        DataSource::Notes,
        DataSource::Boards,
        DataSource::Campaigns,
        DataSource::Outreach,
    ];
    modules.retain(|m| *m != DataSource::Campaigns || !crate::absent::is_module(m.as_str()));
    modules
}

/// What the module takes from the platform handles.
pub(crate) fn deps(p: &Platform) -> ThreadsDeps {
    // The config loader refuses a malformed key, so a decode error here cannot happen; treat it
    // as "no key" (credentials then answer `503 seat_store_unconfigured`) rather than panic.
    let key = p.threads.seat_key_bytes().ok().flatten();
    ThreadsDeps {
        db: p.db.clone(),
        graph: p.graph.clone(),
        events: p.events.clone(),
        identity: p.identity.clone(),
        settings: p.settings.clone(),
        clock: p.clock.clone(),
        leases: wrapt_threads::pool::pool(p.events.clone(), p.clock.clone()),
        seats: Arc::new(AesSeatSecrets::new(key)),
        probe: Arc::new(HttpSeatProbe::new(
            p.threads.seat_probe.clone(),
            p.clock.clone(),
        )),
        repos: p.threads.repos.clone(),
        host_runner_enabled: p.threads.runners.host.enabled,
        host_agent_user: p.threads.runners.host.agent_user.clone(),
        company_modules: company_modules(),
        // A disabled company module (Tasks today) is not granted (ADR-0115, PL7).
        module_probe: Arc::new(p.plugin_gate.clone()),
        sink: Arc::new(RealtimeSink {
            streams: p.streams.clone(),
        }),
        jobs: p.late_jobs.clone(),
        // Delivered only with both the token and the upstream URL: threadd needs the pair.
        github: p.github_repo_access(),
        runner_secrets: p.runner_secrets(),
        // Creating servers at a cloud provider (OV4d): the integrations service's DigitalOcean.
        cloud_servers: p.cloud_servers(),
        pr_linker: wrapt_threads::no_pr_linker(),
        github_api: p.github_api(),
        // Bound by the Loops adapter where it builds the Loops service (AG6d G4).
        loops: p.loops_link.clone(),
        inbox: p.inbox_link.clone(),
        // The console's recordings (purged with a thread's transcript) and the privacy service
        // (`threads.tiering` leaves held threads alone), ADR-0019.
        console: Arc::new(p.console_service.clone()),
        privacy: Arc::new(p.privacy.clone()),
        bindings: Arc::new(p.projects.clone()),
        // The registry's lookup and service (ADR-0112): the project of a request, the caller's
        // projects for the start dialog and a project's members for the skillset edit.
        directory: Arc::new(p.projects.clone()),
        projects: Arc::new(p.projects.clone()),
        // Each person's own credential per provider, never a shared one.
        personal_credentials: p.personal_credentials(),
        // The validated content of enabled harness and skill-pack plugins, pinned per thread at
        // its first binding (PL6, ADR-0115 section 7). Every enabled harness applies to every
        // project until a project picks its own (ADR-0112).
        harness: Arc::new(wrapt_threads::RegistryHarness::new(Arc::new(
            p.plugins.clone(),
        ))),
        // The managed local runner's seam; `serve` binds its supervisor (OV2).
        local_runner: p.threads.local_runner.clone(),
        // The Lima runner's seam; `serve` binds its supervisor (OV4i).
        lima_runner: p.threads.lima_runner.clone(),
        // The files a message names (threads-composer TC6, ADR-0014): the platform's service,
        // as Tasks and Notes take it.
        files: wrapt_files::service(p.files_deps()),
        // The agents' own listings on this computer (OS5b-1): only where the managed local
        // runner's toolchain bundle resolves; a container server has none.
        agent_catalog: crate::agent_catalog::host_source(p),
        // `[threads.pairing]` (OV4b): the settings and the client Wrapt dials machines with.
        // One runtime per process: the link hub attaches to it (OV4c).
        pairing: p
            .threads
            .pairing_runtime
            .get_or_init(|| {
                Arc::new(wrapt_threads::runner::pairing::PairingRuntime::new(
                    pairing_settings(p),
                ))
            })
            .clone(),
    }
}

/// Starts the runner link hub (OV4c) once the sandbox listener is bound at `sandbox`, or answers
/// `None` after one info line saying why the link is off. The link needs Wrapt's link key, which
/// is sealed under `[threads] seat_key`; without it nothing starts, the upgrade route answers
/// `503` and the process behaves as before. Keep the handle for the process lifetime and call
/// `stop` at shutdown.
pub async fn start_link_hub(
    app: &App,
    sandbox: std::net::SocketAddr,
    options: wrapt_threads::runner::link::LinkOptions,
) -> Option<wrapt_threads::runner::link::LinkHubHandle> {
    let deps = deps(&app.platform);
    let key = match wrapt_threads::runner::link_key::load_or_create(&deps).await {
        Ok(key) => key,
        Err(error) => {
            tracing::info!(%error, "the link to paired runners is off");
            return None;
        }
    };
    let console = match &app.platform.terminal {
        Some(terminal) => {
            let gateway = terminal.gateway.clone();
            ConsoleTarget::Live(Arc::new(move || gateway.live().map(|live| live.tunnel)))
        }
        None => ConsoleTarget::Fixed(deps.pairing.settings().link_console_addr().to_owned()),
    };
    // `Control` and `ThreadCore` are served in-process with the sandbox listener's application
    // (RS2 D3), which takes any `Host` here; without it the link stays off, never a raw pipe.
    let http_app = match crate::http::link_app(app) {
        Ok(http_app) => http_app,
        Err(error) => {
            tracing::error!(%error, "the link to paired runners is off: the sandbox application did not build");
            return None;
        }
    };
    let handle = wrapt_threads::runner::link::LinkHub::start(
        deps,
        key,
        wrapt_threads::runner::link::LinkTargets {
            sandbox,
            console,
            app: axum::Router::new().fallback_service(http_app),
        },
        options,
    );
    tracing::info!(address = %sandbox, "the link to paired runners is on");
    Some(handle)
}

/// `[threads.pairing]` as the module takes it, with the public origin the installer is served
/// from (OV4b).
fn pairing_settings(p: &Platform) -> wrapt_threads::runner::pairing::PairingSettings {
    let config = &p.threads.pairing;
    wrapt_threads::runner::pairing::PairingSettings {
        core_url: config.core_url.clone(),
        thread_core_url: config.thread_core_url().map(str::to_owned),
        thread_console_addr: config.thread_console_addr(),
        // Only a release has files to download: `dev` and the commit of an unreleased image are
        // no versions.
        release: semver::Version::parse(&p.release.version)
            .is_ok()
            .then(|| p.release.version.clone()),
        runner_binary_url: config.runner_binary_url.clone(),
        runner_binary_sha256: config.runner_binary_sha256.clone(),
        thread_image: config.thread_image.clone(),
        public_origin: p.http.app_origin.clone(),
        runner_image: config.runner_image.clone(),
        aws_template_url: p.threads.cloud.aws_template_url.clone(),
        aws_installer_url: p.threads.cloud.aws_installer_url.clone(),
        join_port: p.threads.join_port,
        aws_instance_types: p.threads.cloud.aws_instance_types.clone(),
        link_direction: match p.threads.link.direction {
            LinkDirectionSetting::Auto => PairingLinkDirection::Auto,
            LinkDirectionSetting::WraptDials => PairingLinkDirection::WraptDials,
            LinkDirectionSetting::RunnerDials => PairingLinkDirection::RunnerDials,
        },
        link_console_addr: Some(p.threads.link.console_addr.clone()),
        tunnel_ca_dir: match &p.terminal {
            Some(terminal) => Some(terminal.ca_dir().display().to_string()),
            None => config.tunnel_ca_dir.clone(),
        },
    }
}

/// Publishes committed chat events and deltas through the realtime channel streams (plan D5).
/// Nothing happens while the realtime layer does not exist (worker role): the head
/// reconciliation of a connected server delivers what was committed.
struct RealtimeSink {
    streams: LateStreams,
}

impl StreamSink for RealtimeSink {
    fn output<'a>(
        &'a self,
        db: &'a Db,
        key: &'a str,
        seq: u64,
        event: &'a serde_json::Value,
    ) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let Some(streams) = self.streams.get() else {
                return;
            };
            let channel = ChannelTopic::new(CHANNEL_KIND, key, Some(STREAM_OUTPUT));
            if streams.publish_now(db, &channel, seq, event).await.is_err() {
                tracing::debug!("a chat event could not be published; the head check delivers it");
            }
        })
    }

    fn delta(&self, key: &str, data: serde_json::Value) {
        if let Some(streams) = self.streams.get() {
            let channel = ChannelTopic::new(CHANNEL_KIND, key, Some(STREAM_DELTA));
            let _ = streams.publish_ephemeral(&channel, data);
        }
    }
}

/// `thread/output` over `threads.event`.
struct OutputSource {
    deps: ThreadsDeps,
}

impl StreamSource for OutputSource {
    fn replay<'a>(
        &'a self,
        _cx: &'a Ctx,
        channel: &'a ChannelTopic,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Chunk>, StreamError>> {
        Box::pin(async move {
            wrapt_threads::stream::replay(&self.deps, &channel.reference, from, limit)
                .await
                .map(|rows| {
                    rows.into_iter()
                        .map(|(offset, data)| Chunk::new(offset, data))
                        .collect()
                })
                .map_err(|e| StreamError::Unavailable(e.to_string()))
        })
    }

    fn head<'a>(
        &'a self,
        _cx: &'a Ctx,
        channel: &'a ChannelTopic,
    ) -> BoxFuture<'a, Result<u64, StreamError>> {
        Box::pin(async move {
            wrapt_threads::stream::head(&self.deps, &channel.reference)
                .await
                .map_err(|e| StreamError::Unavailable(e.to_string()))
        })
    }
}

/// Read on the thread under its full ACL, for both streams (plan D9): no administrator bypass.
struct ThreadAuthorizer {
    deps: ThreadsDeps,
}

impl ChannelAuthorizer for ThreadAuthorizer {
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        channel: &'a ChannelTopic,
        _mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<bool, AuthzError>> {
        Box::pin(async move {
            wrapt_threads::stream::authorize(&self.deps, principal, &channel.reference)
                .await
                .map_err(|e| AuthzError::Unavailable(e.to_string()))
        })
    }
}

/// Registers `thread/output` (persisted, replayable, with a head) and `thread/delta` (ephemeral,
/// at most 20 chunks a second, consecutive deltas of one message or call concatenated while
/// they wait, the last value kept ten minutes) on the realtime builder, one
/// authorizer for both (plan D5).
pub(crate) fn register_streams(builder: RealtimeBuilder, p: &Platform) -> RealtimeBuilder {
    let deps = deps(p);
    let authorizer = Arc::new(ThreadAuthorizer { deps: deps.clone() });
    builder
        .stream(
            CHANNEL_KIND,
            STREAM_OUTPUT,
            StreamMode::Persisted(Arc::new(OutputSource { deps })),
            authorizer.clone(),
        )
        .stream(
            CHANNEL_KIND,
            STREAM_DELTA,
            StreamMode::Ephemeral {
                max_rate_per_sec: 20,
                keep_last: Duration::from_secs(600),
                merge: Some(Arc::new(wrapt_threads::stream::merge_delta)),
            },
            authorizer,
        )
}

/// The production seat probe (plan D6): `GET /v1/models` at the provider with the seat credential,
/// a generic `User-Agent` and nothing else: no person's name, no email, no thread content. A Codex
/// login made with a ChatGPT account is checked at ChatGPT's backend instead, as Codex checks it
/// (ADR-0054 amendment 2026-12-09).
struct HttpSeatProbe {
    config: SeatProbeConfig,
    /// Tells whether a ChatGPT access token is about to expire.
    clock: Arc<dyn wrapt_core::time::Clock>,
    client: std::sync::OnceLock<Option<reqwest::Client>>,
}

impl HttpSeatProbe {
    fn new(config: SeatProbeConfig, clock: Arc<dyn wrapt_core::time::Clock>) -> Self {
        Self {
            config,
            clock,
            client: std::sync::OnceLock::new(),
        }
    }

    fn client(&self) -> Option<&reqwest::Client> {
        self.client
            .get_or_init(|| {
                // The workspace reqwest has no crypto provider of its own.
                let _ = rustls::crypto::ring::default_provider().install_default();
                reqwest::Client::builder()
                    .user_agent("wrapt-seat-probe")
                    .timeout(Duration::from_secs(15))
                    .redirect(reqwest::redirect::Policy::none())
                    .build()
                    .ok()
            })
            .as_ref()
    }
}

#[async_trait]
impl SeatProbe for HttpSeatProbe {
    async fn check(
        &self,
        provider: BucketProvider,
        credential: CredentialType,
        secret: &SeatSecret,
    ) -> ProbeOutcome {
        let Some(client) = self.client() else {
            return ProbeOutcome::Failed("the probe's HTTP client could not be built".to_owned());
        };
        let token = match credential {
            CredentialType::ClaudeOauthToken
            | CredentialType::AnthropicApiKey
            | CredentialType::OpenaiApiKey => secret.expose().trim().to_owned(),
            // `auth.json`, read as Codex reads it: a ChatGPT login is checked at ChatGPT's
            // backend; an API key at the OpenAI API like any key.
            CredentialType::CodexAuthJson => match codex_login(secret.expose()) {
                Some(CodexLogin::ChatGpt {
                    access_token,
                    account_id,
                    expires_at,
                }) => {
                    return self
                        .chatgpt_usage(client, &access_token, account_id.as_deref(), expires_at)
                        .await;
                }
                Some(CodexLogin::ApiKey(key)) => key,
                None => {
                    return ProbeOutcome::Failed(
                        "the login has no ChatGPT access token or API key the check can use"
                            .to_owned(),
                    );
                }
            },
        };
        let base = match provider {
            BucketProvider::Anthropic | BucketProvider::AnthropicApi => &self.config.anthropic,
            BucketProvider::Openai | BucketProvider::OpenaiApi => &self.config.openai,
        };
        let request = client.get(format!("{}/v1/models", base.trim_end_matches('/')));
        // An Anthropic API key goes in `x-api-key`; every other credential is a bearer.
        let request = match provider {
            BucketProvider::Anthropic => request
                .bearer_auth(token)
                .header("anthropic-version", "2023-06-01")
                .header("anthropic-beta", "oauth-2025-04-20"),
            BucketProvider::AnthropicApi => request
                .header("x-api-key", token)
                .header("anthropic-version", "2023-06-01"),
            BucketProvider::Openai | BucketProvider::OpenaiApi => request.bearer_auth(token),
        };
        match request.send().await {
            Ok(response) => match response.status().as_u16() {
                200..=299 => ProbeOutcome::Healthy,
                401 | 403 => ProbeOutcome::Refused,
                other => ProbeOutcome::Failed(format!("the provider answered {other}")),
            },
            // Never include the error text: it can carry the URL.
            Err(e) if e.is_timeout() => ProbeOutcome::Failed("the provider timed out".to_owned()),
            Err(_) => ProbeOutcome::Failed("the provider could not be reached".to_owned()),
        }
    }

    async fn profile(
        &self,
        provider: BucketProvider,
        _credential: CredentialType,
        secret: &SeatSecret,
    ) -> AccountInfo {
        // OpenAI: the account is read locally from the `id_token`; nothing is asked over the net.
        match provider {
            BucketProvider::Anthropic => self.anthropic_profile(secret.expose().trim()).await,
            // OpenAI reads its account from the `id_token`; an API key has no profile to ask.
            BucketProvider::Openai | BucketProvider::AnthropicApi | BucketProvider::OpenaiApi => {
                AccountInfo::default()
            }
        }
    }
}

/// The most a profile response may weigh before it is dropped unread.
const PROFILE_BODY_CAP: usize = 256 * 1024;

impl HttpSeatProbe {
    /// A Codex ChatGPT login, checked as Codex checks it: `GET {chatgpt}/wham/usage` with the
    /// access token and the `chatgpt-account-id` header (left out when the account is unknown, as
    /// Codex does). Only a 401 is a refusal: anything else (a 403 can be a bot challenge in front
    /// of ChatGPT) leaves the login unconfirmed. A token expired or inside Codex's refresh window
    /// is not sent: Codex would refresh it first, and a 401 for it would take a seat a thread can
    /// still renew out of the pool. The body is never read; no message carries a URL or a body.
    async fn chatgpt_usage(
        &self,
        client: &reqwest::Client,
        access_token: &str,
        account_id: Option<&str>,
        expires_at: Option<i64>,
    ) -> ProbeOutcome {
        let now = self.clock.now().as_jiff().as_second();
        if codex_token_expiring(expires_at, now) {
            return ProbeOutcome::Failed(
                "the login's access token has expired or expires within minutes; Codex renews it \
                 the next time it runs with this login"
                    .to_owned(),
            );
        }
        let mut request = client
            .get(format!(
                "{}/wham/usage",
                self.config.chatgpt.trim_end_matches('/')
            ))
            .bearer_auth(access_token);
        if let Some(account_id) = account_id {
            request = request.header("chatgpt-account-id", account_id);
        }
        match request.send().await {
            Ok(response) => match response.status().as_u16() {
                200..=299 => ProbeOutcome::Healthy,
                401 => ProbeOutcome::Refused,
                other => ProbeOutcome::Failed(format!(
                    "ChatGPT did not confirm the login (it answered {other})"
                )),
            },
            // Never include the error text: it can carry the URL.
            Err(e) if e.is_timeout() => ProbeOutcome::Failed(
                "ChatGPT did not answer in time, so the login is not confirmed".to_owned(),
            ),
            Err(_) => ProbeOutcome::Failed(
                "ChatGPT could not be reached, so the login is not confirmed".to_owned(),
            ),
        }
    }

    /// `GET /api/oauth/profile` with a Claude access token: plan and email, or nothing. A
    /// setup-token lacks the `user:profile` scope and gets 401 or 403, which is "unknown".
    async fn anthropic_profile(&self, token: &str) -> AccountInfo {
        let Some(client) = self.client() else {
            return AccountInfo::default();
        };
        let url = format!(
            "{}/api/oauth/profile",
            self.config.anthropic.trim_end_matches('/')
        );
        let Ok(mut response) = client
            .get(url)
            .bearer_auth(token)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("accept", "application/json")
            .send()
            .await
        else {
            return AccountInfo::default();
        };
        if !response.status().is_success() {
            return AccountInfo::default();
        }
        let mut body = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => {
                    if body.len() + chunk.len() > PROFILE_BODY_CAP {
                        return AccountInfo::default();
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(_) => return AccountInfo::default(),
            }
        }
        serde_json::from_slice::<serde_json::Value>(&body)
            .map(|v| wrapt_threads::pool::account::profile_info(&v))
            .unwrap_or_default()
    }
}

/// Registers the module: stores the handles it makes in `late` and reads the ones it needs.
pub(crate) fn register(app: &mut AppBuilder, late: &super::lates::Lates) {
    late.threads.set(build(app));
}

/// Feeds Threads' registration items to the composition root before shell composition.
fn build(app: &mut AppBuilder) -> LateThreads {
    let late = LateThreads::new();
    app.module(wrapt_threads_api::MODULE, wrapt_threads::SCHEMA)
        .migrations(wrapt_threads::migrator_spec())
        .graph(wrapt_threads::module_graph())
        .events(wrapt_threads::module_events());
    for spec in wrapt_threads::settings() {
        app.setting(spec);
    }
    app.registry_source_with(|db| wrapt_threads::registry_source(db.clone()));
    app.search_provider_with(|db| wrapt_threads::search_provider(db.clone()));
    // Job factories run in every process role: the late cell the Inbox condition checks read is
    // filled here, so the worker that runs the shell's unsnooze job has it too.
    let jobs_late = late.clone();
    app.job_kind_with(move |p| {
        let deps = deps(p);
        jobs_late.set(deps.clone());
        wrapt_threads::dispatch_job(deps)
    });
    app.schedule(wrapt_threads::dispatch_schedule());
    app.job_kind_with(|p| wrapt_threads::uncool_job(deps(p)));
    app.schedule(wrapt_threads::uncool_schedule());
    app.job_kind_with(|p| wrapt_threads::release_watchdog_job(deps(p)));
    app.schedule(wrapt_threads::release_watchdog_schedule());
    app.job_kind_with(|p| wrapt_threads::health_job(deps(p)));
    app.schedule(wrapt_threads::health_schedule());
    app.job_kind_with(|p| wrapt_threads::grants_reconcile_job(deps(p)));
    app.schedule(wrapt_threads::grants_reconcile_schedule());
    app.job_kind_with(|p| wrapt_threads::grants_renew_job(deps(p)));
    app.schedule(wrapt_threads::grants_renew_schedule());
    app.job_kind_with(|p| wrapt_threads::acl_sweep_job(deps(p)));
    app.schedule(wrapt_threads::acl_sweep_schedule());
    app.job_kind_with(|p| wrapt_threads::approval_timeout_job(deps(p)));
    app.schedule(wrapt_threads::approval_timeout_schedule());
    app.job_kind_with(|p| wrapt_threads::idle_suspend_job(deps(p)));
    app.schedule(wrapt_threads::idle_suspend_schedule());
    app.job_kind_with(|p| wrapt_threads::waiting_job(deps(p)));
    app.schedule(wrapt_threads::waiting_schedule());
    // The agents' models as their own CLIs on this computer list them, every six hours and when
    // the start dialog finds a listing missing, old or failed (OS5b-1).
    app.job_kind_with(|p| wrapt_threads::agent_catalog_refresh_job(deps(p)));
    app.schedule(wrapt_threads::agent_catalog_refresh_schedule());
    // A held first message nobody released is sent without its files after 15 minutes (TC6).
    app.job_kind_with(|p| wrapt_threads::first_input_release_job(deps(p)));
    app.schedule(wrapt_threads::first_input_release_schedule());
    app.job_kind_with(|p| wrapt_threads::ttl_job(deps(p)));
    app.schedule(wrapt_threads::ttl_schedule());
    app.job_kind_with(|p| wrapt_threads::tiering_job(deps(p)));
    app.schedule(wrapt_threads::tiering_schedule());
    // Retention of the bookkeeping tables and the ciphertext of dead seats (retention plan D1,
    // D2); runs while the plugin is off.
    app.job_kind_with(|p| wrapt_threads::retention_logs::retention_job((*p.retention).clone()));
    app.schedule(wrapt_threads::retention_logs::retention_schedule());
    // Partitions need DDL rights the module's role does not have: the migrator pool, as the
    // platform's own `events.partitions` uses it (lazy; it connects on first use).
    app.job_kind_with(|p| wrapt_threads::event_partitions_job(deps(p), p.ddl.clone()));
    app.schedule(wrapt_threads::event_partitions_schedule());
    app.job_kind_with(|p| wrapt_threads::contain_job(deps(p)));
    // The C15 privacy handler (SV7 D11): `threads.transcripts` and `threads.trash` are sweeper
    // rules run through its `expire`; `threads.tiering` keeps the snapshot rule and skips held
    // threads.
    app.privacy_with(|p| {
        wrapt_threads::privacy_entry(Arc::new(
            wrapt_threads::ThreadsPrivacy::new(deps(p))
                .with_trash_days(p.retention.threads_thread_trash_days),
        ))
    });
    // Loop-run threads (AG6d): the durable report to Loops (enqueued on demand) and the backstop
    // that ends a run's thread ten minutes after its deadline.
    app.job_kind_with(|p| wrapt_threads::loop_run_report_job(deps(p)));
    app.job_kind_with(|p| wrapt_threads::loop_run_expire_job(deps(p)));
    app.schedule(wrapt_threads::loop_run_expire_schedule());
    // The GitHub tokens of ended or newly restricted threads are revoked each minute, with the
    // kill switch off too (ADR-0057 control 6).
    app.job_kind_with(|p| wrapt_threads::github_tokens_job(deps(p)));
    app.schedule(wrapt_threads::github_tokens_schedule());
    // Servers Wrapt created at a cloud provider are settled each minute (OV4d).
    app.job_kind_with(|p| wrapt_threads::cloud_servers_job(deps(p)));
    app.schedule(wrapt_threads::cloud_servers_schedule());
    app.job_kind_with(|p| wrapt_threads::projects_merge_job(deps(p)));
    app.schedule(wrapt_threads::projects_merge_schedule());
    // The rollout gate (ADR-0112): Threads is adopted when its legacy projects are merged, its
    // live grants are bound and no row is left without a project; the report waits for `late`.
    app.project_adoption(late.adoption());
    for consumer in wrapt_threads::kill::consumers(&late) {
        app.consumer(consumer);
    }
    // Keeps the stored principals of multi-class threads current when a class is granted or
    // revoked (plan threads-ux-v2 D5).
    app.consumer(wrapt_threads::consumers::grant_changed::consumer(&late));
    // Keeps the state of linked pull requests current and links a thread's own branch's pull
    // request (TC9a).
    app.consumer(wrapt_threads::consumers::github_prs::consumer(&late));
    // Keeps the check suites of linked pull requests' heads current (TC9b).
    app.consumer(wrapt_threads::consumers::github_check_suites::consumer(
        &late,
    ));
    // Reads a manually linked pull request again after its link commits (TC9a).
    app.job_kind_with(|p| wrapt_threads::pr_refresh_job(deps(p)));
    // Reads every check suite of a linked pull request's new head (TC9b).
    app.job_kind_with(|p| wrapt_threads::pr_checks_job(deps(p)));
    // The egress directory and the agent alarm are registered before the platform exists; they
    // start answering once the routes factory has filled `late` (plan D12).
    app.egress_directory(late.egress_directory());
    app.agent_alarm(late.agent_alarm());
    // The internal sandbox API (plan D4): the sandbox listener only, for the control plane's
    // service account(s) named in `[threads] control_plane_accounts`.
    let internal_late = late.clone();
    app.internal_routes_with(move |p| {
        let config = p.threads.clone();
        let deps = deps(p);
        internal_late.set(deps.clone());
        // The console's SSH CA route reads it for paired runners (OV4c D9); the sandbox listener
        // may be built without the public routes having run.
        p.threads_late.set(deps.clone());
        // The listed names, and the managed local runner's and the Lima runner's accounts by id
        // while their guarded settings are on (never by name: a same-named account of someone
        // else does not pass). The Lima account also passes while it is `stopping`: the drain
        // still needs it (OV4i, D5).
        let account_deps = deps.clone();
        wrapt_threads::sandbox::router(
            deps,
            Arc::new(move |name: &str, id: uuid::Uuid| {
                config.is_control_plane(name)
                    || wrapt_threads::runner::local::accepts_account(&account_deps, id)
                    || wrapt_threads::runner::lima::accepts_account(&account_deps, id)
            }),
        )
    });
    // The runner-pairing claim and status (OV4b): the machine has no bearer token yet, so these
    // routes sit outside the service-account guard above; signatures and rate limits protect
    // them. Another registration, so the guard's layer does not cover them.
    app.internal_routes_with(move |p| wrapt_threads::sandbox::pairing_router(deps(p)));
    // A file a message names (TC6): the caller is the thread's own agent token, not a service
    // account, so this route is outside the guard too.
    app.internal_routes_with(move |p| wrapt_threads::sandbox::file_router(deps(p)));
    // Files on messages (TC6): the policy is registered now and filled when the routes are built.
    let attachments_late = wrapt_threads::LateAttachments::new();
    app.attachment_policy(
        wrapt_threads_api::MODULE,
        wrapt_threads::attachment_policy(attachments_late.clone()),
    );
    let routes_late = late.clone();
    app.routes_with(move |p| {
        let deps = deps(p);
        attachments_late.set(&deps);
        routes_late.set(deps.clone());
        p.threads_late.set(deps.clone());
        wrapt_threads::routes(deps)
    });
    app.default_console_access(late.console_access());
    for tool in late.mcp_tools() {
        app.mcp_tool(tool);
    }
    app.collection(CollectionSpec::new(
        wrapt_threads_api::COLLECTION,
        wrapt_threads_api::PREFIX,
    ));
    late
}

#[cfg(test)]
mod seat_probe_profile_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Serves one canned answer and hands back the request head it saw.
    async fn serve(
        status: &'static str,
        body: String,
    ) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut seen = Vec::new();
            let mut buf = [0u8; 1024];
            while !seen.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = socket.read(&mut buf).await.unwrap();
                if n == 0 {
                    break;
                }
                seen.extend_from_slice(&buf[..n]);
            }
            let reply = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            let _ = socket.shutdown().await;
            String::from_utf8_lossy(&seen).to_ascii_lowercase()
        });
        (base, task)
    }

    /// The probe's clock in these tests: 2027-01-15, seconds since the epoch.
    const NOW: i64 = 1_800_000_000;

    fn probe(base: &str) -> HttpSeatProbe {
        let now = jiff::Timestamp::from_second(NOW).unwrap();
        HttpSeatProbe::new(
            SeatProbeConfig {
                anthropic: base.to_owned(),
                openai: base.to_owned(),
                chatgpt: format!("{base}/backend-api"),
            },
            Arc::new(wrapt_core::time::ManualClock::new(
                wrapt_core::time::Timestamp::from_jiff(now),
            )),
        )
    }

    #[tokio::test]
    async fn a_profile_answer_gives_email_and_plan() {
        let body = serde_json::json!({
            "account": {"email": "alice@acme.example"},
            "organization": {"organization_type": "claude_max"}
        })
        .to_string();
        let (base, request) = serve("200 OK", body).await;
        let info = probe(&base)
            .profile(
                BucketProvider::Anthropic,
                CredentialType::ClaudeOauthToken,
                &SeatSecret::new("sk-ant-oat01-fictional-1234"),
            )
            .await;
        assert_eq!(info.email.as_deref(), Some("alice@acme.example"));
        assert_eq!(info.plan.as_deref(), Some("Claude Max"));
        let head = request.await.unwrap();
        assert!(head.starts_with("get /api/oauth/profile "), "{head}");
        assert!(head.contains("authorization: bearer sk-ant-oat01-fictional-1234"));
        assert!(head.contains("anthropic-beta: oauth-2025-04-20"));
        assert!(head.contains("accept: application/json"));
    }

    #[tokio::test]
    async fn a_refusal_or_junk_is_unknown_not_an_error() {
        for (status, body) in [
            ("403 Forbidden", "{}".to_owned()),
            ("401 Unauthorized", "{}".to_owned()),
            ("500 Internal Server Error", "{}".to_owned()),
            ("200 OK", "not json".to_owned()),
            ("200 OK", "x".repeat(300 * 1024)),
        ] {
            let (base, _task) = serve(status, body).await;
            let info = probe(&base)
                .profile(
                    BucketProvider::Anthropic,
                    CredentialType::ClaudeOauthToken,
                    &SeatSecret::new("sk-ant-oat01-fictional-1234"),
                )
                .await;
            assert_eq!(info, AccountInfo::default(), "{status}");
        }
    }

    // The Codex check (ADR-0054 amendment 2026-12-09): fictional tokens built here only.

    /// 2100-01-01: an access token that is nowhere near its expiry.
    const FAR: i64 = 4_102_444_800;

    fn jwt(claims: &serde_json::Value) -> String {
        use base64::Engine as _;
        let part = |v: &serde_json::Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string())
        };
        format!(
            "{}.{}.sig",
            part(&serde_json::json!({"alg": "none"})),
            part(claims)
        )
    }

    fn access_token(exp: i64) -> String {
        jwt(&serde_json::json!({"exp": exp, "sub": "fictional-user"}))
    }

    /// A `codex login` file: tokens, a null API key, and optionally the stored account id and an
    /// id_token naming the account in its claim.
    fn chatgpt_auth(access: &str, account: Option<&str>, claim: Option<&str>) -> SeatSecret {
        let mut tokens = serde_json::json!({
            "access_token": access,
            "refresh_token": "rt-0000000000",
        });
        if let Some(account) = account {
            tokens["account_id"] = account.into();
        }
        if let Some(claim) = claim {
            tokens["id_token"] = jwt(&serde_json::json!({
                "email": "alice@acme.example",
                "https://api.openai.com/auth": {"chatgpt_account_id": claim}
            }))
            .into();
        }
        SeatSecret::new(
            serde_json::json!({"auth_mode": "chatgpt", "OPENAI_API_KEY": null, "tokens": tokens})
                .to_string(),
        )
    }

    async fn check_codex(base: &str, secret: &SeatSecret) -> ProbeOutcome {
        probe(base)
            .check(
                BucketProvider::Openai,
                CredentialType::CodexAuthJson,
                secret,
            )
            .await
    }

    /// Asserts that the fake server saw no connection (its task ends only once it has served
    /// one), then stops it.
    async fn assert_no_request(mut task: tokio::task::JoinHandle<String>) {
        let served = tokio::time::timeout(Duration::from_millis(300), &mut task).await;
        task.abort();
        assert!(served.is_err(), "the probe made a request");
    }

    #[tokio::test]
    async fn a_chatgpt_login_is_checked_at_chatgpts_usage_endpoint_with_its_account() {
        let (base, request) = serve("200 OK", r#"{"plan_type":"pro"}"#.to_owned()).await;
        let access = access_token(FAR);
        let outcome = check_codex(
            &base,
            &chatgpt_auth(
                &access,
                Some("acct-1234-example"),
                Some("acct-claim-example"),
            ),
        )
        .await;
        assert_eq!(outcome, ProbeOutcome::Healthy);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /backend-api/wham/usage "), "{head}");
        assert!(
            head.contains(&format!(
                "authorization: bearer {}",
                access.to_ascii_lowercase()
            )),
            "{head}"
        );
        assert!(
            head.contains("chatgpt-account-id: acct-1234-example"),
            "{head}"
        );
        assert!(head.contains("user-agent: wrapt-seat-probe"), "{head}");
    }

    #[tokio::test]
    async fn the_account_header_falls_back_to_the_id_token_and_is_left_out_when_unknown() {
        let access = access_token(FAR);
        let (base, request) = serve("200 OK", "{}".to_owned()).await;
        let outcome = check_codex(
            &base,
            &chatgpt_auth(&access, None, Some("acct-claim-example")),
        )
        .await;
        assert_eq!(outcome, ProbeOutcome::Healthy);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /backend-api/wham/usage "), "{head}");
        assert!(
            head.contains("chatgpt-account-id: acct-claim-example"),
            "{head}"
        );

        let (base, request) = serve("200 OK", "{}".to_owned()).await;
        let outcome = check_codex(&base, &chatgpt_auth(&access, None, None)).await;
        assert_eq!(outcome, ProbeOutcome::Healthy);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /backend-api/wham/usage "), "{head}");
        assert!(!head.contains("chatgpt-account-id"), "{head}");
    }

    #[tokio::test]
    async fn only_a_401_from_chatgpt_is_a_refusal() {
        let access = access_token(FAR);
        let secret = chatgpt_auth(&access, Some("acct-1234-example"), None);
        let (base, _task) = serve("401 Unauthorized", "{}".to_owned()).await;
        assert_eq!(check_codex(&base, &secret).await, ProbeOutcome::Refused);
        // 403 can be a bot challenge in front of ChatGPT: the login is not confirmed, not refused.
        for (status, code) in [
            ("403 Forbidden", "403"),
            ("500 Internal Server Error", "500"),
            ("429 Too Many Requests", "429"),
            ("302 Found", "302"),
        ] {
            let (base, _task) = serve(status, "fictional-challenge-body".to_owned()).await;
            let ProbeOutcome::Failed(message) = check_codex(&base, &secret).await else {
                panic!("{status} is a failure, not a verdict");
            };
            assert_eq!(
                message,
                format!("ChatGPT did not confirm the login (it answered {code})")
            );
            assert!(!message.contains("fictional-challenge-body"));
            assert!(!message.contains(&base));
        }
    }

    #[tokio::test]
    async fn an_expired_or_expiring_access_token_is_not_sent() {
        // Codex refreshes a token within five minutes of its expiry and never sends it; a 401
        // for it would take a refreshable seat out of the pool.
        for exp in [1_000_000_000, NOW + 60, NOW + 300] {
            let (base, task) = serve("401 Unauthorized", "{}".to_owned()).await;
            let outcome = check_codex(&base, &chatgpt_auth(&access_token(exp), None, None)).await;
            assert_eq!(
                outcome,
                ProbeOutcome::Failed(
                    "the login's access token has expired or expires within minutes; Codex \
                     renews it the next time it runs with this login"
                        .to_owned()
                ),
                "exp {exp}"
            );
            assert_no_request(task).await;
        }
        // Just outside the window, by the probe's clock: sent.
        let (base, request) = serve("200 OK", "{}".to_owned()).await;
        let outcome = check_codex(&base, &chatgpt_auth(&access_token(NOW + 301), None, None)).await;
        assert_eq!(outcome, ProbeOutcome::Healthy);
        assert!(
            request
                .await
                .unwrap()
                .starts_with("get /backend-api/wham/usage ")
        );
    }

    #[tokio::test]
    async fn an_unreachable_chatgpt_or_an_unusable_file_is_a_failure_without_the_url() {
        let secret = chatgpt_auth(&access_token(FAR), None, None);
        // Nothing listens on port 9.
        assert_eq!(
            check_codex("http://127.0.0.1:9", &secret).await,
            ProbeOutcome::Failed(
                "ChatGPT could not be reached, so the login is not confirmed".to_owned()
            )
        );
        for text in [
            r#"{"tokens": {}}"#,
            r#"{"auth_mode": "personalAccessToken", "tokens": {"access_token": "fictional"}}"#,
        ] {
            assert_eq!(
                check_codex("http://127.0.0.1:9", &SeatSecret::new(text)).await,
                ProbeOutcome::Failed(
                    "the login has no ChatGPT access token or API key the check can use".to_owned()
                ),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn an_api_key_auth_json_is_checked_at_the_openai_api() {
        let secret = SeatSecret::new(r#"{"OPENAI_API_KEY": "sk-test-0000000000"}"#);
        let (base, request) = serve("200 OK", "{}".to_owned()).await;
        assert_eq!(check_codex(&base, &secret).await, ProbeOutcome::Healthy);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /v1/models "), "{head}");
        assert!(
            head.contains("authorization: bearer sk-test-0000000000"),
            "{head}"
        );
        assert!(!head.contains("chatgpt-account-id"), "{head}");
        // An API key at the API: 401 and 403 stay refusals.
        for status in ["401 Unauthorized", "403 Forbidden"] {
            let (base, _task) = serve(status, "{}".to_owned()).await;
            assert_eq!(
                check_codex(&base, &secret).await,
                ProbeOutcome::Refused,
                "{status}"
            );
        }
    }

    #[tokio::test]
    async fn the_claude_check_is_unchanged() {
        let (base, request) = serve("403 Forbidden", "{}".to_owned()).await;
        let outcome = probe(&base)
            .check(
                BucketProvider::Anthropic,
                CredentialType::ClaudeOauthToken,
                &SeatSecret::new(" sk-ant-oat01-fictional-1234 "),
            )
            .await;
        assert_eq!(outcome, ProbeOutcome::Refused);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /v1/models "), "{head}");
        assert!(head.contains("authorization: bearer sk-ant-oat01-fictional-1234"));
        assert!(head.contains("anthropic-beta: oauth-2025-04-20"));
    }

    #[tokio::test]
    async fn an_api_key_is_checked_at_its_vendors_models_endpoint_in_that_vendors_header() {
        // ADR-0118 OS5c-1: an Anthropic key goes in `x-api-key`, an OpenAI key is a bearer.
        let (base, request) = serve("200 OK", "{}".to_owned()).await;
        let outcome = probe(&base)
            .check(
                BucketProvider::AnthropicApi,
                CredentialType::AnthropicApiKey,
                &SeatSecret::new("sk-ant-api03-fictional-key-1234"),
            )
            .await;
        assert_eq!(outcome, ProbeOutcome::Healthy);
        let head = request.await.unwrap();
        assert!(head.starts_with("get /v1/models "), "{head}");
        assert!(
            head.contains("x-api-key: sk-ant-api03-fictional-key-1234"),
            "{head}"
        );
        assert!(head.contains("anthropic-version: 2023-06-01"), "{head}");
        assert!(!head.contains("authorization:"), "{head}");
        assert!(!head.contains("anthropic-beta"), "{head}");
        let (base, request) = serve("401 Unauthorized", "{}".to_owned()).await;
        let outcome = probe(&base)
            .check(
                BucketProvider::OpenaiApi,
                CredentialType::OpenaiApiKey,
                &SeatSecret::new("sk-proj-fictional-key-5678"),
            )
            .await;
        assert_eq!(outcome, ProbeOutcome::Refused);
        let head = request.await.unwrap();
        assert!(
            head.contains("authorization: bearer sk-proj-fictional-key-5678"),
            "{head}"
        );
        // An API key has no profile to ask for.
        let info = probe("http://127.0.0.1:9")
            .profile(
                BucketProvider::AnthropicApi,
                CredentialType::AnthropicApiKey,
                &SeatSecret::new("sk-ant-api03-fictional-key-1234"),
            )
            .await;
        assert_eq!(info, AccountInfo::default());
    }

    #[tokio::test]
    async fn openai_asks_nothing_over_the_network() {
        // Nothing listens on this port: a network call would fail, and the answer is empty either way,
        // but the probe must not even try (the client is never built for it).
        let info = probe("http://127.0.0.1:9")
            .profile(
                BucketProvider::Openai,
                CredentialType::CodexAuthJson,
                &SeatSecret::new("{}"),
            )
            .await;
        assert_eq!(info, AccountInfo::default());
    }
}
