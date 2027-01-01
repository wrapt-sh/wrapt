//! The admin side of pairing (OV4b, plan D3, D4, D11): the service methods behind
//! `/admin/runner-pairings` and `/admin/runner-pairing-tokens`, and the rendering of the
//! cloud-init block and the installer command.

use async_trait::async_trait;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde_json::json;
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Ctx;
use wrapt_db::{RetryPolicy, retry_tx};
use wrapt_events::{AuditCategory, AuditDraft, AuditOutcome, audit};
use wrapt_runner_pairing::client::{PairError, pair_with_machine_v2};
use wrapt_runner_pairing::{HandshakeError, LinkDirection, LinkInfo, PairingCode, PairingToken};
use wrapt_threads_api::{
    ConfirmPairingInput, HelmTokenInput, PairMachineInput, PairingTokenInput, RunnerDiscovery,
    RunnerHelmToken, RunnerPairing, RunnerPairingInstaller, RunnerPairingList, RunnerPairingMethod,
    RunnerPairingToken, ThreadsError, ThreadsRunnerPairing,
};

use super::link_key::load_or_create;
use super::pairing::{
    self, INSTALLER, NewLink, NewPairing, PairingSettings, TOKEN_TTL, audit_refused,
    create_account, limit, name_conflict, plus, record_pending, revoke_account,
};
use super::pairing_confirm;
use super::schema::valid_name;
use crate::SCHEMA;
use crate::service::{Failure, Service, denied, invalid, unavailable};

const CLOUD_INIT: &str = include_str!("../../assets/runner/cloud-init.yaml");
const CLOUD_INIT_WAIT: &str = include_str!("../../assets/runner/cloud-init-wait.yaml");

/// A double-quoted YAML scalar.
fn yaml_str(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for c in value.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A shell word: bare when it has only safe characters, else single-quoted.
fn shell_word(value: &str) -> String {
    let bare = !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._/:@=+%,-".contains(c));
    if bare {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

/// Where the installer takes `wrapt-sandbox` from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunnerProgram {
    /// `[threads.pairing] runner_binary_url` with its checksum: one file, for one processor.
    File { url: String, sha256: String },
    /// The files of the release this server is: the installer picks its processor's.
    Release(String),
}

impl RunnerProgram {
    /// The settings win over the release. Half of them is a mistake, not a reason for the release.
    fn of(s: &PairingSettings) -> Option<Self> {
        match (&s.runner_binary_url, &s.runner_binary_sha256, &s.release) {
            (Some(url), Some(sha256), _) => Some(Self::File {
                url: url.clone(),
                sha256: sha256.clone(),
            }),
            (None, None, Some(version)) => Some(Self::Release(version.clone())),
            _ => None,
        }
    }

    /// The installer's options.
    fn args(&self) -> Vec<&str> {
        match self {
            Self::File { url, sha256 } => {
                vec!["--sandbox-url", url, "--sandbox-sha256", sha256]
            }
            Self::Release(version) => vec!["--release", version],
        }
    }

    /// The options as items of a YAML flow list.
    fn yaml(&self) -> String {
        let args: Vec<String> = self.args().into_iter().map(yaml_str).collect();
        args.join(", ")
    }
}

/// What the installer needs, all present.
pub(crate) struct InstallerInputs {
    pub(crate) core_url: String,
    pub(crate) program: RunnerProgram,
    pub(crate) thread_image: String,
    pub(crate) public_origin: String,
}

/// The installer settings that are not set, in the order the message names them. `core_url` is
/// not among them: it is the stable address, checked on its own (OV4d D1).
pub(crate) fn missing_installer(s: &PairingSettings) -> Vec<&'static str> {
    if matches!(RunnerProgram::of(s), Some(RunnerProgram::Release(_))) {
        return match s.thread_image {
            Some(_) => Vec::new(),
            None => vec!["thread_image"],
        };
    }
    missing_with_a_file(s)
}

/// Like [`missing_installer`] for the AWS template, which knows one file with its checksum and
/// no release.
pub(crate) fn missing_with_a_file(s: &PairingSettings) -> Vec<&'static str> {
    let mut missing = Vec::new();
    if s.runner_binary_url.is_none() {
        missing.push("runner_binary_url");
    }
    if s.runner_binary_sha256.is_none() {
        missing.push("runner_binary_sha256");
    }
    if s.thread_image.is_none() {
        missing.push("thread_image");
    }
    missing
}

/// The installer inputs, or `PairingUnavailable` naming the settings that are missing.
pub(crate) fn installer_inputs(s: &PairingSettings) -> Result<InstallerInputs, ThreadsError> {
    let mut missing = Vec::new();
    if s.core_url.is_none() {
        missing.push("core_url");
    }
    missing.extend(missing_installer(s));
    let (Some(core_url), Some(program), Some(thread_image)) = (
        s.core_url.clone(),
        RunnerProgram::of(s),
        s.thread_image.clone(),
    ) else {
        return Err(ThreadsError::PairingUnavailable(format!(
            "The installer cannot be offered yet: set {} in [threads.pairing].",
            missing.join(", ")
        )));
    };
    Ok(InstallerInputs {
        core_url,
        program,
        thread_image,
        public_origin: s.public_origin.trim_end_matches('/').to_owned(),
    })
}

/// The installer inputs for a server Wrapt dials (OV4d2): no `core_url`, which a Wrapt without a
/// stable address does not have (the field is empty and [`cloud_init_wait`] ignores it).
///
/// # Errors
/// `PairingUnavailable` naming the installer settings that are missing.
pub(crate) fn installer_inputs_wait(s: &PairingSettings) -> Result<InstallerInputs, ThreadsError> {
    let (Some(program), Some(thread_image)) = (RunnerProgram::of(s), s.thread_image.clone()) else {
        return Err(ThreadsError::PairingUnavailable(format!(
            "The installer cannot be offered yet: set {} in [threads.pairing].",
            missing_installer(s).join(", ")
        )));
    };
    Ok(InstallerInputs {
        core_url: String::new(),
        program,
        thread_image,
        public_origin: s.public_origin.trim_end_matches('/').to_owned(),
    })
}

/// A one-time pairing token, issued.
pub(crate) struct IssuedToken {
    pub(crate) id: Uuid,
    pub(crate) token: PairingToken,
    pub(crate) expires_at: wrapt_core::Timestamp,
}

/// Issues a one-time pairing token in the caller's transaction (OV4b D3, split from the rendering
/// by OV4d M8: the Docker installer, the cloud-init block, a quick-create link and the Helm line
/// each check only their own inputs). Only the hash is stored. For a new profile name it takes
/// the profile-name lock and refuses a name a profile or a live cloud server holds, so the token
/// never names a name somebody else owns.
///
/// # Errors
/// `Conflict` for a name that is taken or reserved.
pub(crate) async fn issue_token(
    tx: &mut wrapt_db::Tx,
    now: wrapt_core::Timestamp,
    profile: Option<&str>,
    adopt: bool,
    by: Uuid,
) -> Result<IssuedToken, Failure> {
    if let (Some(name), false) = (profile, adopt) {
        super::binding::lock_name(tx, name).await?;
        let exists: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM threads.runner_profile WHERE name = $1)",
        )
        .bind(name)
        .fetch_one(&mut **tx)
        .await?;
        if exists || super::cloud::repo::reserved(tx, name, None).await? {
            return Err(ThreadsError::Conflict(
                "A runner profile or a server with this name exists.".to_owned(),
            )
            .into());
        }
    }
    let token = PairingToken::generate().map_err(|e| Failure::from(unavailable(e)))?;
    let hash = token.hash();
    let expires_at = plus(now, TOKEN_TTL);
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO threads.runner_pairing_token
            (id, token_hash, profile, adopt, created_at, created_by, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(id)
    .bind(&hash[..])
    .bind(profile)
    .bind(adopt)
    .bind(now)
    .bind(by)
    .bind(expires_at)
    .execute(&mut **tx)
    .await?;
    Ok(IssuedToken {
        id,
        token,
        expires_at,
    })
}

/// Fills `{{name}}` placeholders in one pass, so a value is never searched for placeholders.
fn render(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::with_capacity(template.len() + 1024);
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        match values.iter().find(|(k, _)| *k == name) {
            Some((_, v)) => out.push_str(v),
            None => out.push_str(&rest[start..start + 2 + end + 2]),
        }
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    out
}

/// The `#cloud-config` block for a server the admin creates: the installer (`0700`) and the
/// token (`0600`, the only place it appears), and the command that runs the installer.
pub(crate) fn cloud_init(inputs: &InstallerInputs, token: &str) -> String {
    render(
        CLOUD_INIT,
        &[
            (
                "installer_b64",
                yaml_str(&STANDARD.encode(INSTALLER.as_bytes())),
            ),
            ("pairing_token", yaml_str(&format!("{token}\n"))),
            ("core_url", yaml_str(&inputs.core_url)),
            ("program", inputs.program.yaml()),
            ("thread_image", yaml_str(&inputs.thread_image)),
        ],
    )
}

/// The `#cloud-config` block for a server Wrapt dials (OV4d2 D3): like [`cloud_init`], with the
/// installer started in wait mode (`--wait-for-wrapt --wrapt-key <Wrapt's public link key>`)
/// instead of `--server`. The token is in the `0600` file only. Every value is YAML-quoted (the
/// key line contains spaces).
pub(crate) fn cloud_init_wait(
    inputs: &InstallerInputs,
    token: &str,
    wrapt_key_line: &str,
) -> String {
    render(
        CLOUD_INIT_WAIT,
        &[
            (
                "installer_b64",
                yaml_str(&STANDARD.encode(INSTALLER.as_bytes())),
            ),
            ("pairing_token", yaml_str(&format!("{token}\n"))),
            ("wrapt_key", yaml_str(wrapt_key_line)),
            ("program", inputs.program.yaml()),
            ("thread_image", yaml_str(&inputs.thread_image)),
        ],
    )
}

/// The command for a server that is already running; the installer asks for the token on its
/// terminal, so the token is never in this command.
pub(crate) fn install_command(inputs: &InstallerInputs) -> String {
    render_install_command(
        &inputs.public_origin,
        Some(&inputs.core_url),
        &inputs.program,
        &inputs.thread_image,
    )
}

/// The command for the code flow: no `--server` and no token, the machine shows a code the
/// administrator types in Wrapt. `None` while the thread image is not configured, or the program
/// neither configured nor part of a release (the installer would refuse to start).
pub(crate) fn code_install_command(s: &PairingSettings) -> Option<String> {
    Some(render_install_command(
        s.public_origin.trim_end_matches('/'),
        None,
        &RunnerProgram::of(s)?,
        s.thread_image.as_deref()?,
    ))
}

fn render_install_command(
    origin: &str,
    server: Option<&str>,
    program: &RunnerProgram,
    thread_image: &str,
) -> String {
    let server = server.map_or_else(String::new, |s| format!(" --server {}", shell_word(s)));
    let program: Vec<String> = program.args().into_iter().map(shell_word).collect();
    format!(
        "curl -fsSL {origin}/runner/install.sh -o wrapt-install.sh && sudo bash wrapt-install.sh \
         --runner{server} {program} --thread-image {image} --home",
        origin = shell_word(origin),
        program = program.join(" "),
        image = shell_word(thread_image),
    )
}

/// What the Helm line needs, all present: the address, the runner image and the thread image
/// (no runner binary).
pub(crate) struct HelmInputs {
    pub(crate) core_url: String,
    pub(crate) runner_image: String,
    pub(crate) thread_image: String,
    pub(crate) public_origin: String,
}

/// The Helm line's inputs, or `PairingUnavailable` naming the first setting that is missing.
pub(crate) fn helm_inputs(s: &PairingSettings) -> Result<HelmInputs, ThreadsError> {
    let (core_url, runner_image, thread_image) =
        match (&s.core_url, &s.runner_image, &s.thread_image) {
            (Some(c), Some(r), Some(t)) => (c.clone(), r.clone(), t.clone()),
            (None, _, _) => return Err(helm_missing("core_url")),
            (_, None, _) => return Err(helm_missing("runner_image")),
            (_, _, None) => return Err(helm_missing("thread_image")),
        };
    Ok(HelmInputs {
        core_url,
        runner_image,
        thread_image,
        public_origin: s.public_origin.trim_end_matches('/').to_owned(),
    })
}

/// [`helm_inputs`] for Wrapt without a stable address (OV4d2): no `core_url`, which the laptop
/// line does not use (the field is empty).
pub(crate) fn helm_inputs_wait(s: &PairingSettings) -> Result<HelmInputs, ThreadsError> {
    let (runner_image, thread_image) = match (&s.runner_image, &s.thread_image) {
        (Some(r), Some(t)) => (r.clone(), t.clone()),
        (None, _) => return Err(helm_missing("runner_image")),
        (_, None) => return Err(helm_missing("thread_image")),
    };
    Ok(HelmInputs {
        core_url: String::new(),
        runner_image,
        thread_image,
        public_origin: s.public_origin.trim_end_matches('/').to_owned(),
    })
}

fn helm_missing(setting: &str) -> ThreadsError {
    ThreadsError::PairingUnavailable(format!(
        "The Kubernetes line cannot be offered yet: set {setting} in [threads.pairing]."
    ))
}

/// The Helm line that installs the runner chart Wrapt serves. The token is never in it: it is
/// read from the file `wrapt-pairing-token` with `--set-file`.
pub(crate) fn helm_command(inputs: &HelmInputs, name: Option<&str>) -> String {
    let release = name.map_or_else(
        || "wrapt-runner".to_owned(),
        |n| format!("wrapt-runner-{n}"),
    );
    format!(
        "helm install {release} {chart} --namespace {release} --create-namespace \
         --set server={server} --set image={image} --set threadImage={thread} \
         --set-file pairingToken=wrapt-pairing-token",
        release = shell_word(&release),
        chart = shell_word(&format!("{}/runner/chart.tgz", inputs.public_origin)),
        server = shell_word(&inputs.core_url),
        image = shell_word(&inputs.runner_image),
        thread = shell_word(&inputs.thread_image),
    )
}

/// The laptop Helm line (OV4d2 D8): the chart's `LoadBalancer` option for the link port and
/// Wrapt's public link key instead of `server`; the agent waits for Wrapt to connect. The token
/// is never in it (`--set-file`), and the key is not a secret.
pub(crate) fn helm_command_wait(
    inputs: &HelmInputs,
    name: Option<&str>,
    wrapt_key_line: &str,
) -> String {
    let release = name.map_or_else(
        || "wrapt-runner".to_owned(),
        |n| format!("wrapt-runner-{n}"),
    );
    format!(
        "helm install {release} {chart} --namespace {release} --create-namespace \
         --set linkService=LoadBalancer --set {key} --set image={image} --set threadImage={thread} \
         --set-file pairingToken=wrapt-pairing-token",
        release = shell_word(&release),
        chart = shell_word(&format!("{}/runner/chart.tgz", inputs.public_origin)),
        key = shell_word(&format!("wraptKey={wrapt_key_line}")),
        image = shell_word(&inputs.runner_image),
        thread = shell_word(&inputs.thread_image),
    )
}

/// `host[:port]` of a machine: no scheme, path, credentials or whitespace.
pub(crate) fn clean_address(address: &str) -> Result<String, ThreadsError> {
    let address = address.trim();
    let ok = !address.is_empty()
        && address.len() <= 255
        && !address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control() || "/@?#\\".contains(c));
    if ok {
        Ok(address.to_owned())
    } else {
        Err(invalid(
            "/address",
            "Use the machine's host name or IP address, with a port when it is not 8097.",
        ))
    }
}

impl Service {
    /// [`Service::run`] without the conversion of the failure, for a caller that tells a unique
    /// violation apart.
    async fn run_failure<T, F>(&self, cx: &Ctx, work: F) -> Result<T, Failure>
    where
        T: Send + 'static,
        F: for<'t> FnMut(
                &'t mut wrapt_db::Tx,
            ) -> futures_core::future::BoxFuture<'t, Result<T, Failure>>
            + Send,
    {
        retry_tx(&self.deps.db, SCHEMA, cx, &RetryPolicy::default(), work).await
    }

    /// Pairing routes that change something: an administrator, no agent, a recent sign-in.
    pub(crate) fn pairing_admin(&self, cx: &Ctx) -> Result<(), ThreadsError> {
        self.runner_admin(cx)?;
        require_step_up(cx.principal(), cx.now()).map_err(denied)
    }

    /// Checks the profile a pairing creates or adopts before anything is dialed or created.
    pub(crate) async fn pairing_target(
        &self,
        cx: &Ctx,
        name: Option<&str>,
        adopt: Option<&str>,
    ) -> Result<(), ThreadsError> {
        if name.is_some() && adopt.is_some() {
            return Err(invalid(
                "/adopt",
                "Give a name or a runner to adopt, not both.",
            ));
        }
        if let Some(name) = name {
            if !valid_name(name) {
                return Err(invalid(
                    "/name",
                    "Use lowercase letters, digits and dashes, starting with a letter, up to 40 characters.",
                ));
            }
            if self.profile_exists(cx, name).await? {
                return Err(ThreadsError::Conflict(
                    "A runner profile with this name exists.".to_owned(),
                ));
            }
        }
        if let Some(adopt) = adopt {
            let row = match self.runner_row(cx, adopt).await {
                Ok(row) => Some(row),
                Err(ThreadsError::NotFound) => None,
                Err(e) => return Err(e),
            };
            pairing::adoptable(row)?;
        }
        Ok(())
    }

    async fn profile_exists(&self, cx: &Ctx, name: &str) -> Result<bool, ThreadsError> {
        match self.runner_row(cx, name).await {
            Ok(_) => Ok(true),
            Err(ThreadsError::NotFound) => Ok(false),
            Err(e) => Err(e),
        }
    }

    /// Audits a refused code pairing and returns the error to answer with.
    async fn refused(
        &self,
        cx: &Ctx,
        reason: &str,
        error: ThreadsError,
        profile: Option<&str>,
        address: &str,
    ) -> ThreadsError {
        audit_refused(&self.deps, cx, "code", reason, profile, Some(address)).await;
        error
    }
}

#[async_trait]
impl ThreadsRunnerPairing for Service {
    async fn discover_machines(&self, cx: &Ctx) -> Result<RunnerDiscovery, ThreadsError> {
        self.runner_admin(cx)?;
        Ok(RunnerDiscovery {
            machines: self.deps.pairing.find().await?,
        })
    }

    async fn pair_machine(
        &self,
        cx: &Ctx,
        input: PairMachineInput,
    ) -> Result<RunnerPairing, ThreadsError> {
        self.pairing_admin(cx)?;
        let runtime = self.deps.pairing.clone();
        let direction = runtime.settings().code_direction();
        // `runner_dials` needs the address the machine dials; `wrapt_dials` hands over the
        // configured one when there is one, else the empty string (plan D5).
        let core_url = match (direction, runtime.settings().core_url.clone()) {
            (_, Some(url)) => url,
            (LinkDirection::WraptDials, None) => String::new(),
            (LinkDirection::RunnerDials, None) => {
                return Err(ThreadsError::PairingUnavailable(
                    "Pairing is not set up: set core_url in [threads.pairing] (the https address \
                     paired machines reach Wrapt at)."
                        .to_owned(),
                ));
            }
        };
        self.pairing_target(cx, input.name.as_deref(), input.adopt.as_deref())
            .await?;
        let address = clean_address(&input.address)?;
        // Wrapt sends only `pair.v2`, which carries its link key: without the key nothing is
        // dialed and nothing is recorded.
        let wrapt_key = load_or_create(&self.deps)
            .await
            .map_err(ThreadsError::from)?;
        let by = cx.principal().user_id.as_uuid();
        // Charged before anything is dialed (D7). A rate-limited attempt is not audited, so a
        // flood cannot fill the log.
        limit(&self.deps, &format!("threads.runner_pairing:admin:{by}"), 5).await?;
        limit(&self.deps, "threads.runner_pairing:instance", 20).await?;

        let wanted = input.adopt.clone().or_else(|| input.name.clone());
        let wanted = wanted.as_deref();
        let Ok(code) = PairingCode::parse(&input.code) else {
            return Err(self
                .refused(
                    cx,
                    "code_invalid",
                    ThreadsError::PairingCodeInvalid,
                    wanted,
                    &address,
                )
                .await);
        };
        let pairing_id = Uuid::now_v7();
        let http = runtime.http()?;
        let link = LinkInfo {
            direction,
            wrapt_key: wrapt_key.public_line().to_owned(),
        };
        let verified = match pair_with_machine_v2(
            &http,
            &address,
            &code,
            &core_url,
            &pairing_id.to_string(),
            link,
        )
        .await
        {
            Ok(v) => v,
            Err(PairError::CodeInvalid | PairError::CodeExpired) => {
                return Err(self
                    .refused(
                        cx,
                        "code_invalid",
                        ThreadsError::PairingCodeInvalid,
                        wanted,
                        &address,
                    )
                    .await);
            }
            Err(PairError::Handshake(HandshakeError::MacInvalid)) => {
                return Err(self
                    .refused(
                        cx,
                        "machine_mac_invalid",
                        ThreadsError::PairingCodeInvalid,
                        wanted,
                        &address,
                    )
                    .await);
            }
            Err(PairError::ProtocolMismatch) => {
                // An OV4b machine: it cannot take the link, and Wrapt never falls back to
                // `pair.v1` (plan D5).
                return Err(self
                    .refused(
                        cx,
                        "runner_update_required",
                        ThreadsError::RunnerUpdateRequired,
                        wanted,
                        &address,
                    )
                    .await);
            }
            Err(PairError::RateLimited) => {
                return Err(ThreadsError::RateLimited {
                    retry_after_secs: 1,
                });
            }
            Err(error) => {
                tracing::info!(%error, "the machine could not be paired");
                return Err(self
                    .refused(
                        cx,
                        "machine_unreachable",
                        ThreadsError::MachineUnreachable,
                        wanted,
                        &address,
                    )
                    .await);
            }
        };
        if let Err(error) = pairing::check_metadata(&verified.metadata) {
            let reason = error.reason().unwrap_or("metadata_invalid");
            return Err(self.refused(cx, reason, error, wanted, &address).await);
        }

        let (account_id, account_name) = create_account(&self.deps, pairing_id).await?;
        let new = NewPairing {
            id: pairing_id,
            method: RunnerPairingMethod::Code,
            name: input.name.clone(),
            adopt: input.adopt.clone(),
            public_key: verified.public_key_line.clone(),
            fingerprint: verified.fingerprint.clone(),
            metadata: verified.metadata.clone(),
            address: Some(address.clone()),
            by,
            account_id,
            account_name,
            server_token: None,
            link: Some(NewLink {
                direction,
                address: (direction == LinkDirection::WraptDials).then(|| address.clone()),
                wrapt_key_fingerprint: wrapt_key.fingerprint().to_owned(),
                versions: verified.metadata.link.clone(),
            }),
        };
        let (service, cx2) = (self.clone(), cx.clone());
        let recorded = self
            .run_failure(cx, move |tx| {
                let (service, cx, new) = (service.clone(), cx2.clone(), new.clone());
                Box::pin(async move { record_pending(&service, tx, &cx, &new).await })
            })
            .await;
        match recorded {
            Ok(row) => {
                // Wrapt dials a machine it has just paired at once (OV4c D6).
                if let Some(hub) = self.deps.pairing.link_hub() {
                    hub.wake();
                }
                row.dto()
            }
            Err(error) => {
                // Nothing was recorded: the account must not outlive the attempt.
                revoke_account(&self.deps, account_id).await;
                let error = name_conflict(error);
                let reason = error.reason().unwrap_or("pairing_failed");
                Err(self.refused(cx, reason, error, wanted, &address).await)
            }
        }
    }

    async fn create_pairing_token(
        &self,
        cx: &Ctx,
        input: PairingTokenInput,
    ) -> Result<RunnerPairingToken, ThreadsError> {
        self.pairing_admin(cx)?;
        let inputs = installer_inputs(self.deps.pairing.settings())?;
        self.pairing_target(cx, input.name.as_deref(), input.adopt.as_deref())
            .await?;
        let by = cx.principal().user_id.as_uuid();
        let now = cx.now();
        let profile = input.adopt.clone().or_else(|| input.name.clone());
        let adopt = input.adopt.is_some();
        let subject = profile
            .clone()
            .filter(|p| valid_name(p))
            .unwrap_or_else(|| "pairing".to_owned());
        let issued = self
            .run(cx, move |tx| {
                let (profile, subject) = (profile.clone(), subject.clone());
                Box::pin(async move {
                    let issued = issue_token(tx, now, profile.as_deref(), adopt, by).await?;
                    audit::record(
                        tx,
                        AuditDraft::new(
                            AuditCategory::Security,
                            "threads.runner_pairing_token_created",
                            AuditOutcome::Success,
                        )
                        .subject(
                            super::api::subject_ref(&subject)?,
                            super::api::subject_id(&subject),
                        )
                        .details(json!({
                            "runner": profile,
                            "adopting": adopt,
                            "expires_at": issued.expires_at.to_string(),
                        })),
                    )
                    .await?;
                    Ok::<_, Failure>(issued)
                })
            })
            .await?;
        let (token, expires_at) = (issued.token, issued.expires_at);
        Ok(RunnerPairingToken {
            expires_at,
            cloud_init: cloud_init(&inputs, token.as_str()),
            install_command: install_command(&inputs),
            token: token.as_str().to_owned(),
        })
    }

    async fn create_helm_token(
        &self,
        cx: &Ctx,
        input: HelmTokenInput,
    ) -> Result<RunnerHelmToken, ThreadsError> {
        self.pairing_admin(cx)?;
        // Without a stable address (Wrapt on a computer) the cluster agent waits for Wrapt to
        // dial it: a join token and Wrapt's public key; with one, everything is as before.
        let laptop = !super::cloud::stable_address(self.deps.pairing.settings());
        let inputs = if laptop {
            helm_inputs_wait(self.deps.pairing.settings())?
        } else {
            helm_inputs(self.deps.pairing.settings())?
        };
        let wrapt_key = if laptop {
            Some(super::join::available_link(&self.deps).await?)
        } else {
            None
        };
        self.pairing_target(cx, input.name.as_deref(), None).await?;
        let by = cx.principal().user_id.as_uuid();
        let now = cx.now();
        let seats = self.deps.seats.clone();
        let profile = input.name.clone();
        let subject = profile
            .clone()
            .filter(|p| valid_name(p))
            .unwrap_or_else(|| "pairing".to_owned());
        let issued = self
            .run(cx, move |tx| {
                let (profile, subject, seats) = (profile.clone(), subject.clone(), seats.clone());
                Box::pin(async move {
                    let issued = if laptop {
                        let join = super::join::issue_join_token(
                            tx,
                            seats.as_ref(),
                            now,
                            profile.as_deref(),
                            by,
                        )
                        .await?;
                        IssuedToken {
                            id: join.id,
                            token: join.token,
                            expires_at: join.expires_at,
                        }
                    } else {
                        issue_token(tx, now, profile.as_deref(), false, by).await?
                    };
                    audit::record(
                        tx,
                        AuditDraft::new(
                            AuditCategory::Security,
                            "threads.runner_pairing_token_created",
                            AuditOutcome::Success,
                        )
                        .subject(
                            super::api::subject_ref(&subject)?,
                            super::api::subject_id(&subject),
                        )
                        .details(json!({
                            "runner": profile,
                            "adopting": false,
                            "kubernetes": true,
                            "expires_at": issued.expires_at.to_string(),
                        })),
                    )
                    .await?;
                    Ok::<_, Failure>(issued)
                })
            })
            .await?;
        let (id, token, expires_at) = (issued.id, issued.token, issued.expires_at);
        let helm_command = match &wrapt_key {
            Some(key) => helm_command_wait(&inputs, input.name.as_deref(), key.public_line()),
            None => helm_command(&inputs, input.name.as_deref()),
        };
        Ok(RunnerHelmToken {
            expires_at,
            helm_command,
            token: token.as_str().to_owned(),
            id: Some(id),
        })
    }

    async fn pairing_installer(&self, cx: &Ctx) -> Result<RunnerPairingInstaller, ThreadsError> {
        self.runner_admin(cx)?;
        Ok(RunnerPairingInstaller {
            install_command: code_install_command(self.deps.pairing.settings()),
        })
    }

    async fn list_pairings(&self, cx: &Ctx) -> Result<RunnerPairingList, ThreadsError> {
        self.runner_admin(cx)?;
        let rows = self
            .run(cx, |tx| Box::pin(async move { pairing::list(tx).await }))
            .await?;
        Ok(RunnerPairingList {
            pairings: rows
                .iter()
                .map(pairing::PairingRow::dto)
                .collect::<Result<_, _>>()?,
        })
    }

    async fn confirm_pairing(
        &self,
        cx: &Ctx,
        id: Uuid,
        input: ConfirmPairingInput,
    ) -> Result<RunnerPairing, ThreadsError> {
        self.pairing_admin(cx)?;
        let (service, cx2) = (self.clone(), cx.clone());
        let outcome = self
            .run(cx, move |tx| {
                let (service, cx, fingerprint) =
                    (service.clone(), cx2.clone(), input.fingerprint.clone());
                Box::pin(async move {
                    pairing_confirm::confirm(&service, tx, &cx, id, &fingerprint).await
                })
            })
            .await?;
        pairing_confirm::revoke_after_commit(&self.deps, &outcome.revoke).await;
        outcome.pairing.dto()
    }

    async fn cancel_pairing(&self, cx: &Ctx, id: Uuid) -> Result<RunnerPairing, ThreadsError> {
        self.pairing_admin(cx)?;
        let (service, cx2) = (self.clone(), cx.clone());
        let outcome = self
            .run(cx, move |tx| {
                let (service, cx) = (service.clone(), cx2.clone());
                Box::pin(async move { pairing_confirm::cancel(&service, tx, &cx, id).await })
            })
            .await?;
        pairing_confirm::revoke_after_commit(&self.deps, &outcome.revoke).await;
        outcome.pairing.dto()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inputs() -> InstallerInputs {
        InstallerInputs {
            core_url: String::new(),
            program: RunnerProgram::File {
                url: "https://downloads.wrapt.example/wrapt-sandbox".to_owned(),
                sha256: "a".repeat(64),
            },
            thread_image: format!("registry.example/wrapt/thread@sha256:{}", "b".repeat(64)),
            public_origin: "https://wrapt.example".to_owned(),
        }
    }

    const KEY: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIExampleExampleExampleExampleExample";
    const TOKEN: &str = "wrpt_pair_EXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLEEXAMPLE";

    /// OV4d2 T4: the wait block is a valid `#cloud-config` whose only copy of the token is the
    /// `0600` file, that starts the installer in wait mode with Wrapt's key and no `--server`.
    #[test]
    fn cloud_init_wait_is_valid_cloud_config_with_the_token_in_the_0600_file() {
        let block = cloud_init_wait(&inputs(), TOKEN, KEY);
        assert!(block.starts_with("#cloud-config"), "{block}");
        assert!(block.len() < 64 * 1024, "DigitalOcean user data limit");
        let doc: serde_norway::Value = serde_norway::from_str(&block).expect("valid YAML");
        let files = doc["write_files"].as_sequence().unwrap();
        let token_file = files
            .iter()
            .find(|f| f["path"] == "/root/wrapt-pairing-token")
            .expect("the token file");
        assert_eq!(token_file["permissions"], "0600");
        assert_eq!(
            token_file["content"].as_str().unwrap(),
            format!("{TOKEN}\n")
        );
        assert_eq!(block.matches(TOKEN).count(), 1, "the token appears once");
        let installer = files
            .iter()
            .find(|f| f["path"] == "/root/wrapt-install.sh")
            .expect("the installer");
        assert_eq!(installer["permissions"], "0700");
        let run: Vec<String> = doc["runcmd"][0]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        let at = |flag: &str| {
            run.iter()
                .position(|a| a == flag)
                .unwrap_or_else(|| panic!("{flag}"))
        };
        assert!(run.contains(&"--wait-for-wrapt".to_owned()));
        assert_eq!(run[at("--wrapt-key") + 1], KEY, "the key is one argument");
        assert_eq!(
            run[at("--pairing-token-file") + 1],
            "/root/wrapt-pairing-token"
        );
        assert!(!run.contains(&"--server".to_owned()), "{run:?}");
        assert_eq!(run[at("--sandbox-sha256") + 1], "a".repeat(64));
    }

    /// The words of a rendered runcmd list or command line.
    fn words(command: &str) -> Vec<String> {
        command.split_whitespace().map(str::to_owned).collect()
    }

    fn run_of(block: &str) -> Vec<String> {
        let doc: serde_norway::Value = serde_norway::from_str(block).expect("valid YAML");
        doc["runcmd"][0]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect()
    }

    /// OV4g2 D4, review M3: the Linux commands for a machine the admin controls (the command,
    /// the code flow's command and both DigitalOcean cloud-init blocks) ask for the root helper
    /// with `--home`, once, as a flag of its own.
    #[test]
    fn the_linux_runner_commands_and_cloud_init_blocks_ask_for_the_home_helper() {
        let settings = PairingSettings {
            runner_binary_url: Some("https://downloads.wrapt.example/wrapt-sandbox".to_owned()),
            runner_binary_sha256: Some("a".repeat(64)),
            thread_image: Some(inputs().thread_image),
            public_origin: "https://wrapt.example".to_owned(),
            ..PairingSettings::default()
        };
        for command in [
            install_command(&inputs()),
            code_install_command(&settings).unwrap(),
        ] {
            assert_eq!(
                words(&command).iter().filter(|w| *w == "--home").count(),
                1,
                "{command}"
            );
        }
        for block in [
            cloud_init(&inputs(), TOKEN),
            cloud_init_wait(&inputs(), TOKEN, KEY),
        ] {
            let run = run_of(&block);
            assert_eq!(run.iter().filter(|w| *w == "--home").count(), 1, "{run:?}");
            assert_eq!(run.last().map(String::as_str), Some("--home"));
        }
    }

    /// A server that was installed from a release names that release: the installer finds the file
    /// of its own processor there. Addresses that somebody set win.
    #[test]
    fn a_release_offers_its_own_files_to_the_installer() {
        let released = PairingSettings {
            release: Some("0.1.0-rc.2".to_owned()),
            thread_image: Some(inputs().thread_image),
            core_url: Some("https://core.wrapt.example".to_owned()),
            public_origin: "https://wrapt.example".to_owned(),
            ..PairingSettings::default()
        };
        assert!(missing_installer(&released).is_empty());
        assert_eq!(
            missing_with_a_file(&released),
            ["runner_binary_url", "runner_binary_sha256"]
        );
        let image = inputs().thread_image;
        assert_eq!(
            code_install_command(&released).unwrap(),
            format!(
                "curl -fsSL https://wrapt.example/runner/install.sh -o wrapt-install.sh && sudo \
                 bash wrapt-install.sh --runner --release 0.1.0-rc.2 --thread-image {image} --home"
            )
        );
        let with_token = installer_inputs(&released).unwrap();
        assert!(install_command(&with_token).contains(
            " --runner --server https://core.wrapt.example --release 0.1.0-rc.2 --thread-image "
        ));
        for block in [
            cloud_init(&with_token, TOKEN),
            cloud_init_wait(&installer_inputs_wait(&released).unwrap(), TOKEN, KEY),
        ] {
            let run = run_of(&block);
            let at = run.iter().position(|w| w == "--release").unwrap();
            assert_eq!(run[at + 1], "0.1.0-rc.2");
            assert!(!run.iter().any(|w| w.starts_with("--sandbox")), "{run:?}");
        }

        let mut set = released.clone();
        set.runner_binary_url = Some("https://downloads.wrapt.example/wrapt-sandbox".to_owned());
        assert_eq!(missing_installer(&set), ["runner_binary_sha256"]);
        assert_eq!(code_install_command(&set), None, "half of the settings");
        set.runner_binary_sha256 = Some("a".repeat(64));
        let command = code_install_command(&set).unwrap();
        assert!(command.contains("--sandbox-url https://downloads.wrapt.example/"));
        assert!(!command.contains("--release"), "{command}");

        let mut no_image = released;
        no_image.thread_image = None;
        assert_eq!(missing_installer(&no_image), ["thread_image"]);
        assert_eq!(code_install_command(&no_image), None);
        assert_eq!(
            missing_installer(&PairingSettings::default()),
            ["runner_binary_url", "runner_binary_sha256", "thread_image"]
        );
    }

    /// OV4g2 D4, review M3: Kubernetes (the chart and its Helm lines), AWS (its template) and
    /// everything of the desktop app's Lima VM never get `--home`.
    #[test]
    fn kubernetes_aws_and_lima_never_get_the_home_flag() {
        let helm = HelmInputs {
            core_url: "https://core.wrapt.example".to_owned(),
            runner_image: format!("registry.example/wrapt/wrapt@sha256:{}", "c".repeat(64)),
            thread_image: inputs().thread_image,
            public_origin: "https://wrapt.example".to_owned(),
        };
        assert!(!helm_command(&helm, Some("cloud-1")).contains("--home"));
        assert!(!helm_command_wait(&helm, Some("cloud-1"), KEY).contains("--home"));
        let assets = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/runner");
        let aws = std::fs::read_to_string(assets.join("aws-runner.yaml")).unwrap();
        assert!(!aws.contains("--home"), "the AWS template");
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let mut chart = Vec::new();
        walk(&assets.join("chart"), &mut chart);
        assert!(!chart.is_empty());
        for file in chart {
            let text = std::fs::read_to_string(&file).unwrap_or_default();
            assert!(!text.contains("--home"), "{}", file.display());
        }
        // The Lima VM of the desktop app and of Wrapt's own Lima runner are set up by code that
        // never renders the installer's command line.
        for source in [
            include_str!("lima.rs"),
            include_str!("../../../../../../apps/desktop/src-tauri/src/lima.rs"),
        ] {
            assert!(!source.contains("--home"));
        }
    }

    #[test]
    fn cloud_init_wait_quotes_every_value() {
        let mut hostile = inputs();
        let url = "https://x.example/a\" b: c # d".to_owned();
        hostile.program = RunnerProgram::File {
            url: url.clone(),
            sha256: "a".repeat(64),
        };
        hostile.thread_image = "img: [1, 2]\n- evil".to_owned();
        let block = cloud_init_wait(&hostile, TOKEN, "ssh-ed25519 AAAA key: \"x\" # c");
        let doc: serde_norway::Value = serde_norway::from_str(&block).expect("valid YAML");
        let run: Vec<String> = doc["runcmd"][0]
            .as_sequence()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_owned())
            .collect();
        assert!(run.contains(&url));
        assert!(run.contains(&hostile.thread_image));
        assert!(run.contains(&"ssh-ed25519 AAAA key: \"x\" # c".to_owned()));
        assert_eq!(doc["runcmd"].as_sequence().unwrap().len(), 1);
    }
}
