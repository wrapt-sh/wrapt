//! Setting up a Wrapt on this computer from the app (the local setup: D1, D2, D7, D9 and D10 of
//! its plan; the screens are the web app's, bundled, since OV6c). The answers are kept here, in
//! memory only: the plugins and the logins of the AI tools. "Set up Wrapt" starts the server; when
//! it is ready the local Wrapt's own page loads hidden at `/setup/local`, takes the answers once,
//! applies them through the server's own APIs and reports each step to the list in front. A step
//! that fails waits for the person's decision there. At the end the hidden page goes on to
//! `/setup`, where the first project is asked for, and Continue under the list brings it to the
//! front. A restart of the app drops all of it.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Host, InstanceApi, Notice, Page, Shell, ShellError, Show, TokenStore, lock};
use crate::ai_tools::{
    AiControl, ConnectError, ConnectMethod, Credential, Found, IMPORT_TIMEOUT, NotImported, TOOLS,
    Tool,
};
use crate::pkce::Secret;
use crate::start::Platform;

/// The local Wrapt's own setup page (a public route of the web app).
pub const SETUP_LOCAL_PATH: &str = "/setup/local";
/// Where its setup goes on once the answers are applied: the first project, which ends it.
pub const SETUP_PATH: &str = "/setup";

/// The steps the local page reports (D10). `ai:<account>` is one per login (OV3b-1: OpenCode
/// gives one per key).
pub const STEP_ACCOUNT: &str = "account";
pub const STEP_WORKTREES: &str = "worktrees";
pub const STEP_FINISH: &str = "finish";

const MAX_PLUGINS: usize = 40;
const MAX_PLUGIN_ID: usize = 64;
const MAX_REASON_CHARS: usize = 300;
const NO_REASON: &str = "This step did not finish.";
/// An API key is some hundred characters; anything much longer is not one.
const MAX_KEY: usize = 4096;

// ---------------------------------------------------------------------------------------------
// The state
// ---------------------------------------------------------------------------------------------

/// What the shell holds of a setup, in memory only.
#[derive(Default)]
pub struct SetupState {
    /// The logins Connect got on the AI page, one per account, until a setup begins with them.
    connected: Vec<Credential>,
    /// Each tool's last Connect, with no secret, so the AI page comes back the same after Back
    /// and forward.
    outcomes: Vec<Outcome>,
    /// The answers of the setup begun in this run of the app, until the local page takes them.
    answers: Option<Answers>,
    /// The setup the "Setting up" page follows, from its begin to its end.
    run: Option<Run>,
}

impl SetupState {
    /// The tool holds no login Wrapt can use any more (OpenCode with no API key): its logins go,
    /// also those kept from a setup whose start failed, with their steps. A
    /// setup whose page already loaded keeps what it has: that page reads its answers once.
    fn forget(&mut self, tool: &str) {
        self.connected.retain(|c| c.tool.id != tool);
        if self.run.as_ref().is_some_and(|r| r.loaded) {
            return;
        }
        if let Some(answers) = self.answers.as_mut() {
            answers.credentials.retain(|c| c.tool.id != tool);
            if let Some(run) = self.run.as_mut() {
                run.steps = planned(&answers.credentials);
            }
        }
    }
}

/// What a tool's last Connect said, besides the logins: what it did not take, and a failure.
struct Outcome {
    tool: &'static str,
    not_imported: Vec<NotImported>,
    failure: Option<Failure>,
}

struct Answers {
    plugins: Vec<String>,
    /// The Start card, which carries the sentence about worktrees, was chosen in this run: the
    /// only way to `begin_local_setup` is through it (D3).
    worktrees_acknowledged: bool,
    credentials: Vec<Credential>,
}

struct Run {
    steps: Vec<Step>,
    /// The person's answer to a failed step, until the page takes it.
    decision: Option<Decision>,
    /// The navigation that started the server for it: the end comes to the front only while no
    /// later one began (the latest navigation wins).
    ticket: u64,
    /// The local page was loaded; only then may it take the answers and report.
    loaded: bool,
    /// The local page applied everything: only Continue is left.
    finished: bool,
}

impl Run {
    /// The local page works on it.
    const fn applies(&self) -> bool {
        self.loaded && !self.finished
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StepState {
    Pending,
    Running,
    Done,
    Failed,
    Skipped,
}

impl StepState {
    /// What the page may report (it never reports `pending`).
    fn reported(text: &str) -> Option<Self> {
        Some(match text {
            "running" => Self::Running,
            "done" => Self::Done,
            "failed" => Self::Failed,
            "skipped" => Self::Skipped,
            _ => return None,
        })
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Running => "running",
            Self::Done => "done",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

struct Step {
    id: String,
    /// The account's name, for `ai:<account>`.
    name: Option<&'static str>,
    /// Worktrees and each AI login may be left out; the account and finishing may not.
    optional: bool,
    state: StepState,
    reason: Option<String>,
}

impl Step {
    fn new(id: String, name: Option<&'static str>, optional: bool) -> Self {
        Self {
            id,
            name,
            optional,
            state: StepState::Pending,
            reason: None,
        }
    }
}

/// The steps of a setup with these logins, in the order the page runs them.
fn planned(credentials: &[Credential]) -> Vec<Step> {
    let mut steps = vec![
        Step::new(STEP_ACCOUNT.to_owned(), None, false),
        Step::new(STEP_WORKTREES.to_owned(), None, true),
    ];
    for credential in credentials {
        steps.push(Step::new(
            format!("ai:{}", credential.account.id),
            Some(credential.account.name),
            true,
        ));
    }
    steps.push(Step::new(STEP_FINISH.to_owned(), None, false));
    steps
}

/// The table's order: by tool, then by the tool's accounts.
fn table_order(credentials: &mut [Credential]) {
    credentials.sort_by_key(|c| {
        (
            TOOLS.iter().position(|t| t.id == c.tool.id),
            c.tool.accounts.iter().position(|a| a.id == c.account.id),
        )
    });
}

/// The plugin ids the include page chose: plain ids only, each once, a bounded list. Whether the
/// server has them is the local page's business (an id it does not list is skipped there).
fn clean_plugins(plugins: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for id in plugins {
        let plain = !id.is_empty()
            && id.len() <= MAX_PLUGIN_ID
            && id.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
            && id
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if plain && !out.contains(&id) && out.len() < MAX_PLUGINS {
            out.push(id);
        }
    }
    out
}

/// An API key the person pasted for a tool that stores none the app could copy (OpenCode). It has
/// no `Debug`: the key is a secret.
#[derive(Deserialize)]
pub struct PastedKey {
    pub account: String,
    pub secret: String,
}

/// The pasted keys as logins: known OpenCode accounts only, each once, and only what can be a key.
fn clean_keys(keys: Vec<PastedKey>) -> Vec<Credential> {
    let mut out: Vec<Credential> = Vec::new();
    for PastedKey { account, secret } in keys {
        let Some((tool, account)) = crate::ai_tools::account(&account) else {
            continue;
        };
        let plain = !secret.is_empty()
            && secret.len() <= MAX_KEY
            && secret.chars().all(|c| c.is_ascii_graphic());
        if plain
            && tool.connect == ConnectMethod::OpencodeImport
            && !out.iter().any(|c| c.account.id == account.id)
        {
            out.push(Credential {
                tool,
                account,
                secret: Secret::new(secret),
            });
        }
    }
    out
}

/// A failed step's reason as the page sent it: text only, one short sentence.
fn clean_reason(reason: Option<&str>) -> String {
    let text: String = reason
        .unwrap_or_default()
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.trim();
    if text.is_empty() {
        return NO_REASON.to_owned();
    }
    if text.chars().count() > MAX_REASON_CHARS {
        let mut cut: String = text.chars().take(MAX_REASON_CHARS).collect();
        cut.push('…');
        cut
    } else {
        text.to_owned()
    }
}

// ---------------------------------------------------------------------------------------------
// What the pages see
// ---------------------------------------------------------------------------------------------

/// One AI tool on the AI page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolOption {
    #[serde(flatten)]
    pub tool: Found,
    /// Connect got a login for it in this run.
    pub connected: bool,
    /// The names of the accounts it gave ("Claude Code", "your Anthropic API key").
    pub imported: Vec<&'static str>,
    /// What its last Connect found and did not take.
    pub not_imported: Vec<NotImported>,
    /// Its last Connect failed, and how.
    pub failure: Option<Failure>,
}

/// A failed Connect, as the AI page shows it again. Never a login.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Failure {
    pub code: &'static str,
    pub message: String,
    pub detail: Option<String>,
}

/// What `local_setup_options` returns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupOptions {
    /// What the pages call this computer.
    pub word: &'static str,
    pub tools: Vec<ToolOption>,
}

/// What `connect_ai_tool` returns: never the login itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(
    tag = "result",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ConnectResult {
    Connected {
        /// The names of the accounts it gave.
        imported: Vec<&'static str>,
        /// What it found and did not take (OpenCode's sign-ins, other providers).
        not_imported: Vec<NotImported>,
    },
    Cancelled,
    Failed {
        code: &'static str,
        /// A sentence for people.
        message: String,
        /// The tool's last output line, redacted, when it ended without a login.
        detail: Option<String>,
        /// What it found and did not take, when it had nothing to take.
        not_imported: Vec<NotImported>,
    },
}

impl ConnectResult {
    fn failed(tool: Option<&Tool>, error: &ConnectError) -> Self {
        let word = Platform::current().word();
        let name = tool.map_or("This tool", |t| t.name);
        let reads = tool.is_some_and(|t| t.connect == ConnectMethod::OpencodeImport);
        let mut not_imported = Vec::new();
        let (message, detail) = match error {
            ConnectError::NoCredential { last_line } => (
                format!("{name} stopped before it gave Wrapt a login."),
                (!last_line.is_empty()).then(|| last_line.clone()),
            ),
            ConnectError::TimedOut if reads => (
                format!(
                    "{name} did not answer within {} seconds.",
                    IMPORT_TIMEOUT.as_secs()
                ),
                None,
            ),
            ConnectError::TimedOut => (
                format!("{name} did not finish signing in within 10 minutes."),
                None,
            ),
            ConnectError::NotFound => (format!("{name} is not on {word}."), None),
            ConnectError::Busy => (
                "Another AI tool is connecting. Wait for it, or cancel it first.".to_owned(),
                None,
            ),
            ConnectError::Start => (format!("{name} could not be started."), None),
            ConnectError::NoApiKey {
                not_imported: found,
            } => {
                not_imported.clone_from(found);
                (
                    format!("{name} has no Anthropic or OpenAI API key stored."),
                    None,
                )
            }
            ConnectError::UnknownVersion => (
                format!(
                    "Wrapt could not read {name}'s version, so it read no keys. Check that `{} --version` works, then try again.",
                    tool.map_or("opencode", |t| t.binary)
                ),
                None,
            ),
            ConnectError::ReadFailed { last_line } => (
                format!("{name} could not list its logins."),
                (!last_line.is_empty()).then(|| last_line.clone()),
            ),
            ConnectError::UnknownTool | ConnectError::Cancelled => {
                ("This tool cannot be connected here.".to_owned(), None)
            }
        };
        Self::Failed {
            code: error.code(),
            message,
            detail,
            not_imported,
        }
    }
}

/// What the "Setting up" page reads (in `local_server_state`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupView {
    /// The local page's steps that apply, in order.
    pub steps: Vec<StepView>,
    /// The server is ready and the local page was loaded.
    pub loaded: bool,
    /// Everything is applied: Continue opens the Wrapt.
    pub finished: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StepView {
    pub id: String,
    /// `pending`, `running`, `done`, `failed` or `skipped`.
    pub state: &'static str,
    /// Why it failed (only with `failed`).
    pub reason: Option<String>,
    /// "Open Wrapt without it" is offered.
    pub optional: bool,
    /// The account's name, for `ai:<account>`.
    pub name: Option<&'static str>,
}

/// What `take_local_setup` returns to the local page, once (D10).
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakenSetup {
    pub plugins: Vec<String>,
    pub worktrees_acknowledged: bool,
    pub credentials: Vec<TakenCredential>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TakenCredential {
    /// The account it becomes (OV3b-1): `claude`, `codex`, `opencode-anthropic`,
    /// `opencode-openai`; the setup step is `ai:<account>`.
    pub account: &'static str,
    pub tool: &'static str,
    pub provider: &'static str,
    pub credential_type: &'static str,
    pub secret: String,
}

impl std::fmt::Debug for TakenSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakenSetup")
            .field("plugins", &self.plugins)
            .field("worktrees_acknowledged", &self.worktrees_acknowledged)
            .field("credentials", &self.credentials)
            .finish()
    }
}

impl std::fmt::Debug for TakenCredential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TakenCredential")
            .field("account", &self.account)
            .field("tool", &self.tool)
            .field("credential_type", &self.credential_type)
            .field("secret", &"<redacted>")
            .finish()
    }
}

/// The person's answer to a failed step, from the "Setting up" page's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    /// "Try again": the failed step runs again, then the rest.
    Retry,
    /// "Open Wrapt without it": an optional step is left out.
    Skip,
}

impl Decision {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Retry => "retry",
            Self::Skip => "skip",
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The shell
// ---------------------------------------------------------------------------------------------

impl<A: InstanceApi, T: TokenStore, H: Host> Shell<A, T, H> {
    /// Gives the shell the AI tools of this computer. Once; a second call keeps the first.
    pub fn attach_ai_tools(&self, ai: Arc<dyn AiControl>) {
        let _ = self.ai.set(ai);
    }

    /// The AI page: every supported tool, whether it is on this computer, and whether Connect got
    /// a login for it in this run.
    pub async fn local_setup_options(&self) -> SetupOptions {
        let found = match self.ai.get() {
            Some(ai) => ai.options().await,
            None => TOOLS
                .iter()
                .map(|t| Found {
                    id: t.id,
                    name: t.name,
                    byline: t.byline,
                    found: false,
                    version: None,
                    local_models: Vec::new(),
                })
                .collect(),
        };
        let setup = lock(&self.setup);
        SetupOptions {
            word: Platform::current().word(),
            tools: found
                .into_iter()
                .map(|tool| {
                    let imported: Vec<&'static str> = setup
                        .connected
                        .iter()
                        .filter(|c| c.tool.id == tool.id)
                        .map(|c| c.account.name)
                        .collect();
                    let outcome = setup.outcomes.iter().find(|o| o.tool == tool.id);
                    ToolOption {
                        connected: !imported.is_empty(),
                        imported,
                        not_imported: outcome.map(|o| o.not_imported.clone()).unwrap_or_default(),
                        failure: outcome.and_then(|o| o.failure.clone()),
                        tool,
                    }
                })
                .collect(),
        }
    }

    /// Connect (D6; OV3b-1 for OpenCode's keys). The logins stay in memory for the setup; the page
    /// learns only how it went, and what was not taken.
    pub async fn connect_ai_tool(&self, id: &str) -> ConnectResult {
        let tool = crate::ai_tools::tool(id);
        let result = match self.ai.get() {
            Some(ai) => ai.connect(id).await,
            None => Err(ConnectError::NotFound),
        };
        let answer = match result {
            Ok(connection) => {
                let mut setup = lock(&self.setup);
                setup.connected.retain(|c| c.tool.id != connection.tool.id);
                let imported = connection
                    .credentials
                    .iter()
                    .map(|c| c.account.name)
                    .collect();
                setup.connected.extend(connection.credentials);
                table_order(&mut setup.connected);
                ConnectResult::Connected {
                    imported,
                    not_imported: connection.not_imported,
                }
            }
            // Cancel leaves the page as it was.
            Err(ConnectError::Cancelled) => return ConnectResult::Cancelled,
            Err(error) => ConnectResult::failed(tool, &error),
        };
        if let Some(tool) = tool {
            let outcome = match &answer {
                ConnectResult::Connected { not_imported, .. } => Outcome {
                    tool: tool.id,
                    not_imported: not_imported.clone(),
                    failure: None,
                },
                ConnectResult::Failed {
                    code,
                    message,
                    detail,
                    not_imported,
                } => Outcome {
                    tool: tool.id,
                    not_imported: not_imported.clone(),
                    failure: Some(Failure {
                        code,
                        message: message.clone(),
                        detail: detail.clone(),
                    }),
                },
                ConnectResult::Cancelled => return answer,
            };
            let mut setup = lock(&self.setup);
            if matches!(answer, ConnectResult::Failed { code, .. } if code == "no_api_key") {
                setup.forget(tool.id);
            }
            setup.outcomes.retain(|o| o.tool != tool.id);
            setup.outcomes.push(outcome);
        }
        answer
    }

    /// "Cancel" on the AI page: the running sign-in is stopped.
    pub fn cancel_ai_connect(&self) {
        if let Some(ai) = self.ai.get() {
            ai.cancel();
        }
    }

    /// "Set up Wrapt": keeps the answers in memory, then sets up and starts the local server as the
    /// Start choice does. When it is ready, the local Wrapt's own setup page loads hidden behind
    /// the list. `keys` are API keys the person pasted, beside the logins Connect got.
    ///
    /// # Errors
    /// [`ShellError::LocalUnavailable`] where no local server can run; [`ShellError::SetupRunning`]
    /// while a setup's page already runs; the errors of the Start choice.
    pub async fn begin_local_setup(
        &self,
        plugins: Vec<String>,
        keys: Vec<PastedKey>,
    ) -> Result<(), ShellError> {
        let plugins = clean_plugins(plugins);
        let pasted = clean_keys(keys);
        if !self.local.get().is_some_and(|c| c.available()) {
            return Err(ShellError::LocalUnavailable);
        }
        // The same Continue sent again while its start is under way: the answers stay as they
        // are, and the first one goes on (see `claim_local_start`).
        let Some(_start) = self.claim_local_start() else {
            return Ok(());
        };
        {
            let mut setup = lock(&self.setup);
            if setup.run.as_ref().is_some_and(Run::applies) {
                return Err(ShellError::SetupRunning);
            }
            // A setup that did not get far (its start failed) keeps its logins, unless the tool
            // was connected again since.
            let mut credentials = setup
                .answers
                .take()
                .map(|a| a.credentials)
                .unwrap_or_default();
            // A tool connected again since replaces all of that tool's logins (OpenCode gives two).
            let mut again = std::mem::take(&mut setup.connected);
            // A pasted key stands in for a tool Connect got nothing from.
            let connected: Vec<&str> = again.iter().map(|c| c.tool.id).collect();
            let pasted: Vec<Credential> = pasted
                .into_iter()
                .filter(|p| !connected.contains(&p.tool.id))
                .collect();
            again.extend(pasted);
            credentials.retain(|c| !again.iter().any(|n| n.tool.id == c.tool.id));
            credentials.extend(again);
            table_order(&mut credentials);
            setup.run = Some(Run {
                steps: planned(&credentials),
                decision: None,
                ticket: 0,
                loaded: false,
                finished: false,
            });
            setup.answers = Some(Answers {
                plugins,
                worktrees_acknowledged: true,
                credentials,
            });
        }
        let begun = self.begin_local_claimed(true).await;
        if begun.is_err() {
            // Nothing started: the logins go back to the AI page's list.
            let mut setup = lock(&self.setup);
            setup.run = None;
            if let Some(answers) = setup.answers.take() {
                setup.connected = answers.credentials;
            }
        }
        begun
    }

    /// Whether a setup begun in this run waits for its server to be ready.
    pub(super) fn setup_waiting(&self) -> bool {
        let setup = lock(&self.setup);
        setup.answers.is_some() && setup.run.as_ref().is_some_and(|r| !r.loaded)
    }

    /// Gives up a setup whose page has not loaded (the person went elsewhere, or the Wrapt was
    /// already set up): its answers and logins are dropped. A setup whose page runs goes on.
    pub(super) fn drop_waiting_setup(&self) {
        let mut setup = lock(&self.setup);
        if !setup.run.as_ref().is_some_and(|r| r.loaded) {
            setup.run = None;
            setup.answers = None;
        }
    }

    pub(super) fn drop_setup(&self) {
        let mut setup = lock(&self.setup);
        setup.run = None;
        setup.answers = None;
    }

    /// The server is ready for the setup that waited (the navigation `ticket` started it): the
    /// local entry's webview loads `/setup/local` hidden, and the "Setting up" page stays in
    /// front. A page that cannot load gives the setup up; opening the Wrapt later then shows the
    /// web wizard (D7).
    pub(super) async fn load_local_setup(&self, id: &str, ticket: u64) -> Result<(), ShellError> {
        let instance = self.instance(id)?;
        if let Some(page) = self.blocked_by(&instance).await {
            self.drop_setup();
            self.show_for(ticket, &page);
            return Ok(());
        }
        let Some(url) = instance.origin.join(SETUP_LOCAL_PATH) else {
            self.drop_setup();
            return Err(ShellError::NotFound);
        };
        {
            let mut setup = lock(&self.setup);
            let Some(run) = setup.run.as_mut() else {
                return Ok(());
            };
            run.ticket = ticket;
            run.loaded = true;
        }
        let _guard = self.instance_lock(id).await;
        match self
            .host
            .load_instance_hidden(&instance, &url, &|| self.is_latest(ticket))
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                self.drop_setup();
                Ok(())
            }
            Err(_) => {
                self.drop_setup();
                self.show_for(ticket, &Page::Notice(Notice::OpenFailed));
                Ok(())
            }
        }
    }

    /// The local page asks for the answers (`caller` is its entry): once, and only the local
    /// entry's page, after it was loaded for this setup. The logins leave the shell's memory.
    #[must_use]
    pub fn take_local_setup(&self, caller: &str) -> Option<TakenSetup> {
        if !self.is_local_instance(caller) {
            return None;
        }
        let mut setup = lock(&self.setup);
        if !setup.run.as_ref().is_some_and(Run::applies) {
            return None;
        }
        let answers = setup.answers.take()?;
        Some(TakenSetup {
            plugins: answers.plugins,
            worktrees_acknowledged: answers.worktrees_acknowledged,
            credentials: answers
                .credentials
                .into_iter()
                .map(|c| TakenCredential {
                    account: c.account.id,
                    tool: c.tool.id,
                    provider: c.account.provider,
                    credential_type: c.account.credential_type,
                    secret: c.secret.expose().to_owned(),
                })
                .collect(),
        })
    }

    /// The local page reports one step; the "Setting up" page shows it.
    ///
    /// # Errors
    /// [`ShellError::NoSetup`] outside a setup whose page runs, or from another webview;
    /// [`ShellError::SetupStep`] for a step or state that is not this setup's;
    /// [`ShellError::SetupRequired`] for a required step reported as skipped.
    pub fn local_setup_step(
        &self,
        caller: &str,
        step: &str,
        state: &str,
        reason: Option<&str>,
    ) -> Result<(), ShellError> {
        if !self.is_local_instance(caller) {
            return Err(ShellError::NoSetup);
        }
        let state = StepState::reported(state).ok_or(ShellError::SetupStep)?;
        let mut setup = lock(&self.setup);
        let run = setup
            .run
            .as_mut()
            .filter(|r| r.applies())
            .ok_or(ShellError::NoSetup)?;
        let at = run
            .steps
            .iter()
            .position(|s| s.id == step)
            .ok_or(ShellError::SetupStep)?;
        if state == StepState::Skipped && !run.steps[at].optional {
            return Err(ShellError::SetupRequired);
        }
        if state == StepState::Failed {
            // A decision left from an earlier failure is not for this one.
            run.decision = None;
        }
        let entry = &mut run.steps[at];
        entry.state = state;
        entry.reason = (state == StepState::Failed).then(|| clean_reason(reason));
        Ok(())
    }

    /// The local page asks, while a step it reported failed, what the person decided: `retry`,
    /// `skip` or `none`. A decision is handed out once.
    ///
    /// # Errors
    /// [`ShellError::NoSetup`] outside a setup whose page runs, or from another webview.
    pub fn local_setup_decision(&self, caller: &str) -> Result<&'static str, ShellError> {
        if !self.is_local_instance(caller) {
            return Err(ShellError::NoSetup);
        }
        let mut setup = lock(&self.setup);
        let run = setup
            .run
            .as_mut()
            .filter(|r| r.applies())
            .ok_or(ShellError::NoSetup)?;
        Ok(run.decision.take().map_or("none", Decision::as_str))
    }

    /// The "Setting up" page's buttons on a failed step: "Try again" or "Open Wrapt without it".
    ///
    /// # Errors
    /// [`ShellError::NoSetup`] when no step has failed; [`ShellError::SetupRequired`] for `skip`
    /// while the failed step is one the setup needs (the account or finishing).
    pub fn decide_local_setup(&self, decision: Decision) -> Result<(), ShellError> {
        let mut setup = lock(&self.setup);
        let run = setup.run.as_mut().ok_or(ShellError::NoSetup)?;
        let failed = run
            .steps
            .iter()
            .find(|s| s.state == StepState::Failed)
            .ok_or(ShellError::NoSetup)?;
        if decision == Decision::Skip && !failed.optional {
            return Err(ShellError::SetupRequired);
        }
        run.decision = Some(decision);
        Ok(())
    }

    /// The local page applied everything: it goes on to [`SETUP_PATH`] where it is, hidden, with
    /// the session setup just used. The list in front says so and offers Continue
    /// ([`Self::open_local_setup`]); the front never changes by itself.
    ///
    /// # Errors
    /// [`ShellError::NoSetup`] outside a setup whose page runs, or from another webview.
    pub async fn local_setup_done(&self, caller: &str) -> Result<(), ShellError> {
        if !self.is_local_instance(caller) {
            return Err(ShellError::NoSetup);
        }
        {
            let mut setup = lock(&self.setup);
            let run = setup
                .run
                .as_mut()
                .filter(|r| r.applies())
                .ok_or(ShellError::NoSetup)?;
            run.finished = true;
            setup.answers = None;
        }
        let instance = self.instance(caller)?;
        let url = instance
            .origin
            .join(SETUP_PATH)
            .ok_or(ShellError::NotFound)?;
        let _guard = self.instance_lock(caller).await;
        // Not fatal when it cannot be loaded: the Wrapt asks for its first project wherever it
        // is opened.
        let _ = self.host.show_instance(&instance, &url, Show::InPlace);
        self.host.instances_changed(&self.instances());
        Ok(())
    }

    /// Continue under the finished list: the new Wrapt comes to the front as it is, at its first
    /// project, and the setup is over for the app ([`Self::opened_set_up`]).
    ///
    /// # Errors
    /// [`ShellError::NoSetup`] while nothing has finished; the errors of an ordinary open.
    pub async fn open_local_setup(&self) -> Result<(), ShellError> {
        let finished = lock(&self.setup).run.as_ref().is_some_and(|r| r.finished);
        if !finished {
            return Err(ShellError::NoSetup);
        }
        let id = lock(&self.store).local().map(|i| i.id.clone());
        let id = id.ok_or(ShellError::NotFound)?;
        self.open_instance(&id, None).await?;
        Ok(())
    }

    /// The local Wrapt came to the front, by Continue or from the list: a finished setup is over,
    /// and Start asks its questions again instead of showing the old list.
    pub(super) fn opened_set_up(&self) {
        let mut setup = lock(&self.setup);
        if setup.run.as_ref().is_some_and(|r| r.finished) {
            setup.run = None;
        }
    }

    /// The setup the "Setting up" page follows, if one runs.
    #[must_use]
    pub fn setup_view(&self) -> Option<SetupView> {
        let setup = lock(&self.setup);
        let run = setup.run.as_ref()?;
        Some(SetupView {
            loaded: run.loaded,
            finished: run.finished,
            steps: run
                .steps
                .iter()
                .map(|s| StepView {
                    id: s.id.clone(),
                    state: s.state.as_str(),
                    reason: s.reason.clone(),
                    optional: s.optional,
                    name: s.name,
                })
                .collect(),
        })
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn plugin_ids_are_plain_unique_and_bounded() {
        let ids = clean_plugins(vec![
            "tasks".into(),
            "notes".into(),
            "tasks".into(),
            "web-analytics".into(),
            "<b>x</b>".into(),
            String::new(),
            "-x".into(),
            "Tasks".into(),
            "a".repeat(65),
        ]);
        assert_eq!(ids, ["tasks", "notes", "web-analytics"]);
        let many: Vec<String> = (0..100).map(|i| format!("p{i}")).collect();
        assert_eq!(clean_plugins(many).len(), MAX_PLUGINS);
    }

    #[test]
    fn a_reason_is_one_short_line_of_text() {
        assert_eq!(clean_reason(None), NO_REASON);
        assert_eq!(clean_reason(Some("  \n ")), NO_REASON);
        assert_eq!(
            clean_reason(Some("Git is\nnot installed")),
            "Git is not installed"
        );
        assert_eq!(
            clean_reason(Some(&"x".repeat(400))).chars().count(),
            MAX_REASON_CHARS + 1
        );
    }

    #[test]
    fn a_taken_setup_never_prints_its_secret() {
        let taken = TakenSetup {
            plugins: vec!["tasks".into()],
            worktrees_acknowledged: true,
            credentials: vec![TakenCredential {
                account: "claude",
                tool: "claude",
                provider: "anthropic",
                credential_type: "claude_oauth_token",
                secret: "sk-ant-oat01-Fictional".into(),
            }],
        };
        assert!(!format!("{taken:?}").contains("Fictional"));
        let json = serde_json::to_value(&taken).unwrap();
        assert_eq!(json["worktreesAcknowledged"], true);
        assert_eq!(
            json["credentials"][0]["credentialType"],
            "claude_oauth_token"
        );
        assert_eq!(json["credentials"][0]["secret"], "sk-ant-oat01-Fictional");
    }

    #[test]
    fn a_failed_connect_says_why_in_words_and_never_carries_a_login() {
        let failed = ConnectResult::failed(
            crate::ai_tools::tool("codex"),
            &ConnectError::NoCredential {
                last_line: "Error: login failed".into(),
            },
        );
        assert_eq!(
            serde_json::to_value(&failed).unwrap(),
            serde_json::json!({
                "result": "failed",
                "code": "no_credential",
                "message": "Codex stopped before it gave Wrapt a login.",
                "detail": "Error: login failed",
                "notImported": [],
            })
        );
        assert_eq!(
            serde_json::to_value(ConnectResult::Connected {
                imported: vec!["Claude Code"],
                not_imported: vec![],
            })
            .unwrap(),
            serde_json::json!({
                "result": "connected",
                "imported": ["Claude Code"],
                "notImported": [],
            })
        );
    }
}
