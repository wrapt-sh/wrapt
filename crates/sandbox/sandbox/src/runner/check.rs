//! `wrapt-sandbox runner test` and `runner doctor` (OS4b-3, ADR-0117 sections 5 and 6).
//!
//! * [`test_profile`] reaches one profile's backend and reports what it found: the secret
//!   references resolve, the backend answers, its identity is the one the core recorded, its
//!   capabilities are the ones announced. With [`TestOptions::lifecycle`] it also claims a
//!   machine, makes a workspace, attaches, detaches, terminates and deletes it, then checks the
//!   inventory for leftovers.
//! * [`doctor_prerequisites`] checks the local prerequisites of the profiles this process would
//!   serve, through an injectable [`PrereqProbe`].
//!
//! Every failing step gives one plain sentence and a hint. Secrets are never printed: a
//! reference is named, its value never read into a message.

use std::{fmt::Write as _, future::Future, path::PathBuf, time::Duration};

use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use wrapt_threads_api::internal::RunnerProfileView;

use super::{Profile, SecretResolver};
use crate::{host::doctor::DoctorReport as HostReport, provider::*};

/// How one step ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StepStatus {
    Ok,
    Fail,
    Skipped,
    /// A check that was asked for could not be run completely; it is not a failure.
    Incomplete,
}

impl StepStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Fail => "fail",
            Self::Skipped => "skipped",
            Self::Incomplete => "incomplete",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Ok => "ok     ",
            Self::Fail => "FAIL   ",
            Self::Skipped => "skipped",
            Self::Incomplete => "partial",
        }
    }
}

/// One line of a report: a plain sentence and, when it failed, what to do about it.
#[derive(Clone, Debug)]
pub struct Step {
    pub id: &'static str,
    pub status: StepStatus,
    pub detail: String,
    pub hint: Option<String>,
}

impl Step {
    #[must_use]
    pub fn ok(id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            status: StepStatus::Ok,
            detail: detail.into(),
            hint: None,
        }
    }

    #[must_use]
    pub fn fail(id: &'static str, detail: impl Into<String>, hint: impl Into<String>) -> Self {
        Self {
            id,
            status: StepStatus::Fail,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    #[must_use]
    pub fn skipped(id: &'static str, detail: impl Into<String>) -> Self {
        Self {
            id,
            status: StepStatus::Skipped,
            detail: detail.into(),
            hint: None,
        }
    }

    /// A requested check that could not run completely. Not a failure; the hint says what to do.
    #[must_use]
    pub fn incomplete(
        id: &'static str,
        detail: impl Into<String>,
        hint: impl Into<String>,
    ) -> Self {
        Self {
            id,
            status: StepStatus::Incomplete,
            detail: detail.into(),
            hint: Some(hint.into()),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id, "status": self.status.as_str(),
            "detail": self.detail, "hint": self.hint,
        })
    }

    fn write_text(&self, out: &mut String) {
        let _ = writeln!(
            out,
            "  {}  {}: {}",
            self.status.label(),
            self.id,
            self.detail
        );
        if let Some(hint) = &self.hint {
            let _ = writeln!(out, "           Hint: {hint}");
        }
    }
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

// --- runner test ---

/// What `runner test` may do.
#[derive(Clone, Debug)]
pub struct TestOptions {
    /// Also claim, attach, detach, terminate and delete a probe machine and workspace.
    pub lifecycle: bool,
    /// The longest any one backend call may take.
    pub timeout: Duration,
}

impl Default for TestOptions {
    fn default() -> Self {
        Self {
            lifecycle: false,
            timeout: Duration::from_secs(30),
        }
    }
}

/// What `runner test` found.
#[derive(Clone, Debug)]
pub struct TestReport {
    pub profile: String,
    pub kind: String,
    pub steps: Vec<Step>,
    /// The live capabilities that matter to a person, as name and value.
    pub summary: Vec<(String, String)>,
}

impl TestReport {
    #[must_use]
    pub fn new(profile: impl Into<String>, kind: impl Into<String>) -> Self {
        Self {
            profile: profile.into(),
            kind: kind.into(),
            steps: Vec::new(),
            summary: Vec::new(),
        }
    }

    /// 0 when no step failed, 1 otherwise.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        u8::from(self.steps.iter().any(|s| s.status == StepStatus::Fail))
    }

    /// Whether every step that was asked for ran to its end.
    #[must_use]
    pub fn complete(&self) -> bool {
        !self
            .steps
            .iter()
            .any(|s| s.status == StepStatus::Incomplete)
    }

    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Runner test: {} ({})", self.profile, self.kind);
        for step in &self.steps {
            step.write_text(&mut out);
        }
        if !self.summary.is_empty() {
            let _ = writeln!(out, "Capabilities of the live runner:");
            for (name, value) in &self.summary {
                let _ = writeln!(out, "  {name}: {value}");
            }
        }
        let _ = writeln!(
            out,
            "{}",
            if self.exit_code() != 0 {
                "Result: the runner has problems; see the hints above."
            } else if !self.complete() {
                "Result: no step failed, but the check is incomplete; see the hint above."
            } else {
                "Result: the runner works."
            }
        );
        out
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        let summary: serde_json::Map<String, Value> = self
            .summary
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        json!({
            "profile": self.profile, "kind": self.kind, "ok": self.exit_code() == 0,
            "complete": self.complete(),
            "steps": self.steps.iter().map(Step::to_json).collect::<Vec<_>>(),
            "summary": summary,
        })
    }
}

/// The secret references of `view` resolve. Only reference names are ever reported.
#[must_use]
pub fn check_references(view: &RunnerProfileView, secrets: &SecretResolver) -> Step {
    let Some(refs) = view.secret_refs.as_object() else {
        return Step::ok("resolve", "The profile names no secret references.");
    };
    let mut missing = Vec::new();
    for reference in refs.values().filter_map(Value::as_str) {
        if secrets.resolve(reference).is_err() {
            missing.push(reference.to_owned());
        }
    }
    if missing.is_empty() {
        return Step::ok(
            "resolve",
            format!("All {} secret reference(s) resolve.", refs.len()),
        );
    }
    Step::fail(
        "resolve",
        format!(
            "The control plane cannot resolve {}.",
            missing
                .iter()
                .map(|r| format!("`{r}`"))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        "Set that environment variable for the control plane, put the file under --secrets-dir, or set the stored secret with `wrapt runner secret set` (a `store:` reference is fetched from the core while no other control plane holds the profile; a reference is a name, never the value).",
    )
}

/// The facts a person cares about, as plain words.
const SUMMARY_FIELDS: [&str; 6] = [
    "isolation",
    "persistence",
    "snapshots",
    "docker_in_thread",
    "egress",
    "reachability",
];

fn plain(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

async fn bounded<T>(
    timeout: Duration,
    call: impl Future<Output = Result<T, SandboxError>>,
) -> Result<T, String> {
    match tokio::time::timeout(timeout, call).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => Err(one_line(&e.to_string())),
        Err(_) => Err("it did not answer in time".into()),
    }
}

/// Reaches the backend of `profile` and reports. `view` is what the core holds for the profile
/// (`None` for an implicit `default` the core has not recorded yet).
pub async fn test_profile(
    profile: &Profile,
    view: Option<&RunnerProfileView>,
    secrets: &SecretResolver,
    options: &TestOptions,
) -> TestReport {
    let mut report = TestReport::new(&profile.name, &profile.kind);
    report.steps.push(match view {
        Some(view) => check_references(view, secrets),
        None => Step::skipped(
            "resolve",
            "The profile is built from this process's own settings; there are no references.",
        ),
    });

    let live = profile.capabilities();
    let live_json = serde_json::to_value(&live).unwrap_or_default();
    for field in SUMMARY_FIELDS {
        if let Some(value) = live_json.get(field) {
            report.summary.push((field.replace('_', " "), plain(value)));
        }
    }

    let reach = bounded(options.timeout, profile.provider.inventory()).await;
    let reached = reach.is_ok();
    report.steps.push(match reach {
        Ok(inventory) => Step::ok(
            "reach",
            format!(
                "The backend answered: {} machine(s), {} workspace(s) here.",
                inventory.machines.len(),
                inventory.workspaces.len()
            ),
        ),
        Err(why) => Step::fail(
            "reach",
            format!("The backend could not be reached: {why}."),
            "Check that the Docker daemon or the cluster is running and that this machine can connect to it; `runner doctor` checks the local prerequisites.",
        ),
    });

    report.steps.push(identity_step(profile, view));
    report.steps.push(capabilities_step(&live_json, view));

    if options.lifecycle {
        let (lifecycle, cleanup) = lifecycle_steps(profile, &live, reached, options.timeout).await;
        report.steps.push(lifecycle);
        if let Some(cleanup) = cleanup {
            report.steps.push(cleanup);
        }
    } else {
        report.steps.push(Step::skipped(
            "lifecycle",
            "Nothing was created; run with --lifecycle to start and remove a probe machine.",
        ));
    }
    report
}

fn identity_step(profile: &Profile, view: Option<&RunnerProfileView>) -> Step {
    let Some(recorded) = view.and_then(|v| v.backend_identity.as_deref()) else {
        return Step::skipped(
            "identity",
            "The core has not recorded a backend for this profile yet; the first announce will.",
        );
    };
    if recorded == profile.backend_identity {
        Step::ok(
            "identity",
            format!("This is the backend the core recorded ({recorded})."),
        )
    } else {
        Step::fail(
            "identity",
            format!(
                "The core recorded backend {recorded}, but this process reached {}.",
                profile.backend_identity
            ),
            "Point the profile at its original backend, or ask an administrator to create a new profile for this one.",
        )
    }
}

fn capabilities_step(live: &Value, view: Option<&RunnerProfileView>) -> Step {
    let Some(announced) = view
        .map(|v| &v.capabilities)
        .and_then(Value::as_object)
        .filter(|o| !o.is_empty())
    else {
        return Step::skipped(
            "capabilities",
            "No capabilities were announced for this profile yet.",
        );
    };
    let live_map = live.as_object().cloned().unwrap_or_default();
    let mut keys: Vec<&String> = announced.keys().chain(live_map.keys()).collect();
    keys.sort();
    keys.dedup();
    let differences: Vec<String> = keys
        .into_iter()
        .filter(|k| announced.get(*k) != live_map.get(*k))
        .map(|k| {
            let show = |v: Option<&Value>| v.map_or("missing".to_owned(), plain);
            format!(
                "{k} (announced {}, live {})",
                show(announced.get(k)),
                show(live_map.get(k))
            )
        })
        .collect();
    if differences.is_empty() {
        Step::ok(
            "capabilities",
            "The live capabilities match the announced ones.",
        )
    } else {
        Step::fail(
            "capabilities",
            format!(
                "The live runner differs from what was announced in: {}.",
                differences.join(", ")
            ),
            "Restart the control plane so it announces the current capabilities, or fix the provider settings that changed.",
        )
    }
}

/// The probe: claim, workspace, attach, detach, terminate, delete, then the inventory.
async fn lifecycle_steps(
    profile: &Profile,
    caps: &Capabilities,
    reached: bool,
    timeout: Duration,
) -> (Step, Option<Step>) {
    if !reached {
        return (
            Step::skipped(
                "lifecycle",
                "Skipped because the backend could not be reached.",
            ),
            None,
        );
    }
    if profile.context.is_some() {
        return (
            Step::incomplete(
                "lifecycle",
                "A host runner needs a bound thread and its policy context, so the lifecycle check was not run.",
                "Start a real thread on this runner to prove its lifecycle; the other steps above still apply.",
            ),
            None,
        );
    }
    let suffix = uuid::Uuid::now_v7().simple().to_string();
    let Ok(sandbox) = format!("wp-probe-{}", &suffix[suffix.len() - 12..]).parse::<SandboxId>()
    else {
        return (
            Step::fail(
                "lifecycle",
                "The probe could not name itself.",
                "This is a bug; report it.",
            ),
            None,
        );
    };
    let provider = &profile.provider;
    let size = caps.sizes.first().copied().unwrap_or(Size::FourX16);
    let zone = caps.zones.first().cloned().unwrap_or_else(Zone::local);
    let launch = LaunchSettings {
        size,
        channel: ImageChannel::Stable,
        thread: None,
    };
    let token = |label: &str| format!("{sandbox}-{label}").parse::<ClientToken>();

    let mut machine: Option<Machine> = None;
    let mut workspace: Option<Workspace> = None;
    let mut attached = false;
    let mut terminated = false;
    let mut deleted = false;
    let outcome: Result<(), (&'static str, String)> = async {
        let tokens = (
            token("claim").map_err(|e| ("claim", e.to_string()))?,
            token("ws").map_err(|e| ("create a workspace", e.to_string()))?,
        );
        let claimed = bounded(
            timeout,
            provider.claim(&ClaimRequest {
                token: tokens.0,
                sandbox: sandbox.clone(),
                launch: launch.clone(),
                zone: Some(zone.clone()),
            }),
        )
        .await
        .map_err(|e| ("claim a machine", e))?;
        machine = Some(claimed.clone());
        let created = bounded(
            timeout,
            provider.create_workspace(&WorkspaceRequest {
                token: tokens.1,
                sandbox: sandbox.clone(),
                size_gb: 1,
                zone: claimed.zone.clone(),
                launch: launch.clone(),
                from: None,
            }),
        )
        .await
        .map_err(|e| ("create a workspace", e))?;
        workspace = Some(created.clone());
        let on = bounded(timeout, provider.attach(&claimed, &created.id))
            .await
            .map_err(|e| ("attach", e))?;
        attached = true;
        machine = Some(on.clone());
        bounded(timeout, provider.detach(&on, &created.id))
            .await
            .map_err(|e| ("detach", e))?;
        attached = false;
        bounded(timeout, provider.terminate(&on))
            .await
            .map_err(|e| ("terminate", e))?;
        terminated = true;
        bounded(timeout, provider.delete_workspace(&created.id))
            .await
            .map_err(|e| ("delete the workspace", e))?;
        deleted = true;
        Ok(())
    }
    .await;

    // Clean up whatever is left, even when a step failed.
    let mut cleanup_notes = Vec::new();
    if let (Some(m), Some(ws)) = (&machine, &workspace)
        && attached
        && let Err(e) = bounded(timeout, provider.detach(m, &ws.id)).await
    {
        cleanup_notes.push(format!("detach: {e}"));
    }
    if let Some(m) = &machine
        && !terminated
        && let Err(e) = bounded(timeout, provider.terminate(m)).await
    {
        cleanup_notes.push(format!("terminate: {e}"));
    }
    if let Some(ws) = &workspace
        && !deleted
        && let Err(e) = bounded(timeout, provider.delete_workspace(&ws.id)).await
    {
        cleanup_notes.push(format!("delete the workspace: {e}"));
    }

    // A create that worked at the provider but then errored or timed out left no handle above:
    // find whatever carries the probe's sandbox id in the inventory and remove it.
    if outcome.is_err() || !cleanup_notes.is_empty() {
        recover_from_inventory(provider.as_ref(), &sandbox, timeout, &mut cleanup_notes).await;
    }

    let lifecycle = match &outcome {
        Ok(()) => Step::ok(
            "lifecycle",
            "A probe machine was claimed, attached, detached, terminated and its workspace deleted.",
        ),
        Err((what, why)) => Step::fail(
            "lifecycle",
            format!("The probe could not {what}: {why}."),
            "See the backend's own log for the cause; the probe removed what it had made.",
        ),
    };
    let cleanup = match bounded(timeout, provider.inventory()).await {
        Err(why) => Step::fail(
            "cleanup",
            format!("The probe could not check what is left behind: {why}."),
            "Look for resources named like `wp-probe-...` on the backend and remove them.",
        ),
        Ok(inventory) => {
            let left = inventory
                .machines
                .iter()
                .filter(|m| m.sandbox == sandbox)
                .count()
                + inventory
                    .workspaces
                    .iter()
                    .filter(|w| w.sandbox == sandbox)
                    .count()
                + inventory
                    .snapshots
                    .iter()
                    .filter(|s| s.sandbox == sandbox)
                    .count();
            if left == 0 && cleanup_notes.is_empty() {
                Step::ok("cleanup", "Nothing of the probe remains in the inventory.")
            } else if left == 0 {
                Step::ok(
                    "cleanup",
                    format!(
                        "Nothing of the probe remains in the inventory (cleanup reported: {}).",
                        cleanup_notes.join("; ")
                    ),
                )
            } else {
                Step::fail(
                    "cleanup",
                    format!("{left} resource(s) of the probe (`{sandbox}`) remain after cleanup."),
                    format!("Remove the resources named `{sandbox}` on the backend by hand."),
                )
            }
        }
    };
    (lifecycle, Some(cleanup))
}

/// Removes every machine, workspace and snapshot the inventory attributes to the probe's
/// sandbox id (every resource the probe makes is named by it, in its id and its tokens).
async fn recover_from_inventory(
    provider: &dyn SandboxProvider,
    sandbox: &SandboxId,
    timeout: Duration,
    notes: &mut Vec<String>,
) {
    let inventory = match bounded(timeout, provider.inventory()).await {
        Ok(inventory) => inventory,
        Err(why) => {
            notes.push(format!("inventory: {why}"));
            return;
        }
    };
    for entry in inventory.machines.iter().filter(|m| &m.sandbox == sandbox) {
        let machine = Machine::from(entry.clone());
        if let Some(ws) = &entry.attached_workspace
            && let Err(e) = bounded(timeout, provider.detach(&machine, ws)).await
        {
            notes.push(format!("detach {}: {e}", entry.id));
        }
        if let Err(e) = bounded(timeout, provider.terminate(&machine)).await {
            notes.push(format!("terminate {}: {e}", entry.id));
        }
    }
    for entry in inventory
        .workspaces
        .iter()
        .filter(|w| &w.sandbox == sandbox)
    {
        if let Err(e) = bounded(timeout, provider.delete_workspace(&entry.id)).await {
            notes.push(format!("delete workspace {}: {e}", entry.id));
        }
    }
    for entry in inventory.snapshots.iter().filter(|s| &s.sandbox == sandbox) {
        if let Err(e) = bounded(timeout, provider.delete_snapshot(&entry.id)).await {
            notes.push(format!("delete snapshot {}: {e}", entry.id));
        }
    }
}

// --- runner doctor ---

/// What the doctor reads from the machine. The real one is [`SystemPrereqProbe`].
#[async_trait::async_trait]
pub trait PrereqProbe: Send + Sync {
    fn env_var(&self, name: &str) -> Option<String>;
    fn file_readable(&self, path: &std::path::Path) -> bool;
    fn is_dir(&self, path: &std::path::Path) -> bool;
    /// The permission bits of a file or directory, when known.
    fn mode(&self, path: &std::path::Path) -> Option<u32>;
    /// Whether a Docker daemon answers at `host`. The host may be a secret: no detail returns.
    async fn docker_answers(&self, host: &SecretString) -> bool;
}

/// The real machine.
pub struct SystemPrereqProbe;

#[async_trait::async_trait]
impl PrereqProbe for SystemPrereqProbe {
    fn env_var(&self, name: &str) -> Option<String> {
        wrapt_core::legacy_env::var(name)
    }
    fn file_readable(&self, path: &std::path::Path) -> bool {
        std::fs::File::open(path).is_ok()
    }
    fn is_dir(&self, path: &std::path::Path) -> bool {
        path.is_dir()
    }
    fn mode(&self, path: &std::path::Path) -> Option<u32> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::metadata(path)
                .ok()
                .map(|m| m.permissions().mode() & 0o777)
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    }
    async fn docker_answers(&self, host: &SecretString) -> bool {
        use crate::local::{BollardDocker, docker::DockerOps};
        let ask = async {
            let docker = BollardDocker::connect(host.expose_secret()).await.ok()?;
            docker.info().await.ok()
        };
        tokio::time::timeout(Duration::from_secs(10), ask)
            .await
            .ok()
            .flatten()
            .is_some()
    }
}

/// What a profile needs on this machine.
pub enum Setup {
    Docker {
        host: SecretString,
    },
    K8s {
        namespace: String,
        /// A kubeconfig file path named by the profile.
        kubeconfig: Option<PathBuf>,
        /// The kubeconfig comes from a secret reference (resolved above).
        kubeconfig_from_secret: bool,
        /// The named kubeconfig context, when the profile selects one.
        context: Option<String>,
    },
    Host,
}

/// One profile the doctor looks at. `setup` is an error sentence when the profile could not be
/// turned into a setup (it names references, never values).
pub struct ProfileSetup {
    pub name: String,
    pub kind: String,
    /// The secret references the profile names.
    pub refs: Vec<String>,
    /// The resolver holding this profile's prefetched `store:` values; the shared one when
    /// absent (`store:` names are per profile, so they are never merged).
    pub resolver: Option<SecretResolver>,
    pub setup: Result<Setup, String>,
}

/// The host runner's part of the doctor.
pub enum HostCheck {
    /// Not configured, so not checked.
    Skipped(String),
    /// The existing host doctor report, unchanged.
    Report(Box<HostReport>),
}

/// What the doctor checks.
pub struct DoctorInput {
    /// The core token file, when one is configured; else the environment variable is checked.
    pub token_file: Option<PathBuf>,
    pub secrets_dir: Option<PathBuf>,
    pub profiles: Vec<ProfileSetup>,
    pub host: HostCheck,
}

/// One section of the doctor's report.
#[derive(Clone, Debug)]
pub struct DoctorSection {
    pub id: String,
    pub title: String,
    pub status: StepStatus,
    pub checks: Vec<Step>,
    /// The host section carries the host doctor's own JSON and text.
    pub report: Option<Value>,
    pub text: Option<String>,
}

impl DoctorSection {
    fn of_checks(id: impl Into<String>, title: impl Into<String>, checks: Vec<Step>) -> Self {
        let status = if checks.iter().any(|c| c.status == StepStatus::Fail) {
            StepStatus::Fail
        } else {
            StepStatus::Ok
        };
        Self {
            id: id.into(),
            title: title.into(),
            status,
            checks,
            report: None,
            text: None,
        }
    }
}

/// What the doctor found.
#[derive(Clone, Debug)]
pub struct DoctorReport {
    pub sections: Vec<DoctorSection>,
}

impl DoctorReport {
    /// 0 when nothing failed (a skipped section is not a failure), 1 otherwise.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        u8::from(self.sections.iter().any(|s| s.status == StepStatus::Fail))
    }

    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::from("Runner doctor\n");
        for section in &self.sections {
            let _ = writeln!(out, "\n{} ({})", section.title, section.status.as_str());
            match &section.text {
                Some(text) => {
                    for line in text.lines() {
                        let _ = writeln!(out, "  {line}");
                    }
                }
                None => section.checks.iter().for_each(|c| c.write_text(&mut out)),
            }
        }
        out
    }

    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.exit_code() == 0,
            "sections": self.sections.iter().map(|s| json!({
                "id": s.id, "title": s.title, "status": s.status.as_str(),
                "checks": s.checks.iter().map(Step::to_json).collect::<Vec<_>>(),
                "report": s.report,
            })).collect::<Vec<_>>(),
        })
    }
}

/// The same credential rule the controller uses ([`crate::k8s::kube_credential_source`]), over
/// the doctor's probe.
fn kube_source_step(probe: &dyn PrereqProbe, context: Option<&str>) -> Step {
    use crate::k8s::{KubeSource, kube_credential_source};
    let home = probe.env_var("HOME").map(PathBuf::from);
    let source = kube_credential_source(
        false,
        context,
        &|name| probe.env_var(name),
        home.as_deref(),
        &|path| probe.file_readable(path),
    );
    let in_context = context.map_or_else(String::new, |c| format!(" (context `{c}`)"));
    match source {
        KubeSource::KubeconfigEnv(path) => Step::ok(
            "kubeconfig",
            format!(
                "Credentials come from the KUBECONFIG file {}{in_context}.",
                path.display()
            ),
        ),
        KubeSource::DefaultKubeconfig(path) => Step::ok(
            "kubeconfig",
            format!(
                "Credentials come from the default kubeconfig {}{in_context}.",
                path.display()
            ),
        ),
        KubeSource::InCluster => Step::ok(
            "kubeconfig",
            "The control plane runs in a cluster and has its own credentials.",
        ),
        KubeSource::Document => Step::ok("kubeconfig", "The kubeconfig comes from the profile."),
        KubeSource::Missing => Step::fail(
            "kubeconfig",
            format!(
                "No Kubernetes credentials were found{in_context}: no kubeconfig on KUBECONFIG, no ~/.kube/config{}.",
                if context.is_some() {
                    " (a named context needs a kubeconfig file)"
                } else {
                    " and this process is not inside a cluster"
                }
            ),
            "Give the profile a `kubeconfig` path or secret reference, set KUBECONFIG or create ~/.kube/config for the control plane's user, or run the control plane in the cluster.",
        ),
    }
}

/// Checks the local prerequisites of the profiles in `input`.
pub async fn doctor_prerequisites(
    probe: &dyn PrereqProbe,
    secrets: &SecretResolver,
    input: &DoctorInput,
) -> DoctorReport {
    let mut sections = vec![control_plane_section(probe, input)];
    for profile in &input.profiles {
        sections.push(profile_section(probe, secrets, profile).await);
    }
    sections.push(match &input.host {
        HostCheck::Skipped(why) => DoctorSection {
            id: "host".into(),
            title: "Host runner".into(),
            status: StepStatus::Skipped,
            checks: vec![Step::skipped("host", why.clone())],
            report: None,
            text: None,
        },
        HostCheck::Report(report) => DoctorSection {
            id: "host".into(),
            title: "Host runner".into(),
            status: if report.exit_code() == 0 {
                StepStatus::Ok
            } else {
                StepStatus::Fail
            },
            checks: Vec::new(),
            report: Some(report.to_json()),
            text: Some(report.to_text()),
        },
    });
    DoctorReport { sections }
}

fn control_plane_section(probe: &dyn PrereqProbe, input: &DoctorInput) -> DoctorSection {
    let mut checks = Vec::new();
    checks.push(match &input.token_file {
        Some(path) if probe.file_readable(path) => {
            Step::ok("core_token", "The core token file can be read.")
        }
        Some(path) => Step::fail(
            "core_token",
            format!("The core token file {} cannot be read.", path.display()),
            "Check the path given to --core-token-file and that this user may read it.",
        ),
        None if probe
            .env_var("WRAPT_SANDBOX_CORE_TOKEN")
            .is_some_and(|t| !t.trim().is_empty()) =>
        {
            Step::ok("core_token", "The core token is set in the environment.")
        }
        None => Step::fail(
            "core_token",
            "There is no core token: no token file and WRAPT_SANDBOX_CORE_TOKEN is empty.",
            "Give the control plane its token with --core-token-file or WRAPT_SANDBOX_CORE_TOKEN.",
        ),
    });
    let uses_files = input
        .profiles
        .iter()
        .any(|p| p.refs.iter().any(|r| r.starts_with("file:")));
    if uses_files {
        checks.push(match &input.secrets_dir {
            None => Step::fail(
                "secrets_dir",
                "A profile uses a `file:` reference but no secrets directory is set.",
                "Set --secrets-dir (or WRAPT_SANDBOX_SECRETS_DIR) to the directory that holds the files.",
            ),
            Some(dir) if !probe.is_dir(dir) => Step::fail(
                "secrets_dir",
                format!("The secrets directory {} does not exist.", dir.display()),
                "Create it, owned by the control plane's user, and put the secret files in it.",
            ),
            Some(dir) if probe.mode(dir).is_some_and(|m| m & 0o022 != 0) => Step::fail(
                "secrets_dir",
                format!(
                    "The secrets directory {} can be written by other users.",
                    dir.display()
                ),
                "Run `chmod go-w` on it so only the control plane's user can change the secrets.",
            ),
            Some(_) => Step::ok("secrets_dir", "The secrets directory exists and is not writable by others."),
        });
    }
    DoctorSection::of_checks("control_plane", "Control plane", checks)
}

async fn profile_section(
    probe: &dyn PrereqProbe,
    secrets: &SecretResolver,
    profile: &ProfileSetup,
) -> DoctorSection {
    let title = format!("Profile {} ({})", profile.name, profile.kind);
    let id = format!("profile:{}", profile.name);
    let secrets = profile.resolver.as_ref().unwrap_or(secrets);
    let missing: Vec<String> = profile
        .refs
        .iter()
        .filter(|r| secrets.resolve(r).is_err())
        .map(|r| format!("`{r}`"))
        .collect();
    if !missing.is_empty() {
        return DoctorSection::of_checks(
            id,
            title,
            vec![Step::fail(
                "references",
                format!("The control plane cannot resolve {}.", missing.join(", ")),
                "Set that environment variable, put the file under --secrets-dir, or set the stored secret with `wrapt runner secret set` (a reference is a name, never the value).",
            )],
        );
    }
    let setup = match &profile.setup {
        Ok(setup) => setup,
        Err(why) => {
            return DoctorSection::of_checks(
                id,
                title,
                vec![Step::fail(
                    "configuration",
                    one_line(why),
                    "Fix the profile's settings (`wrapt runner show` lists them) or the flags of this command.",
                )],
            );
        }
    };
    let mut checks = Vec::new();
    if !profile.refs.is_empty() {
        checks.push(Step::ok("references", "All secret references resolve."));
    }
    match setup {
        Setup::Docker { host } => checks.push(if probe.docker_answers(host).await {
            Step::ok("docker", "The Docker daemon answers.")
        } else {
            Step::fail(
                "docker",
                "The Docker daemon at the configured host does not answer.",
                "Check that Docker is running and that the profile's host (socket or tunnel) is up.",
            )
        }),
        Setup::K8s {
            namespace,
            kubeconfig,
            kubeconfig_from_secret,
            context,
        } => {
            checks.push(if namespace.is_empty() {
                Step::fail(
                    "namespace",
                    "No Kubernetes namespace is set.",
                    "Set the profile's `namespace`.",
                )
            } else {
                Step::ok("namespace", format!("The namespace is {namespace}."))
            });
            checks.push(match (kubeconfig, kubeconfig_from_secret) {
                (_, true) => Step::ok("kubeconfig", "The kubeconfig comes from a secret reference."),
                (Some(path), false) if probe.file_readable(path) => {
                    Step::ok("kubeconfig", "The kubeconfig file can be read.")
                }
                (Some(path), false) => Step::fail(
                    "kubeconfig",
                    format!("The kubeconfig file {} cannot be read.", path.display()),
                    "Check the profile's `kubeconfig` path and that the control plane's user may read it.",
                ),
                (None, false) => kube_source_step(probe, context.as_deref()),
            });
        }
        Setup::Host => checks.push(Step::ok(
            "host",
            "A host profile: its prerequisites are in the Host runner section.",
        )),
    }
    DoctorSection::of_checks(id, title, checks)
}
