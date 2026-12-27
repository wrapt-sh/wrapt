//! Setting up a Wrapt on this computer from the app (the local setup, T5): the answers in memory,
//! Connect, the hidden setup page, its steps and the person's decisions, the end, and what a
//! restart or another choice on Start leaves.

use std::sync::atomic::AtomicUsize;

use super::local::{LocalRig, Script, URL, failed, local_rig};
use super::*;
use crate::ai_tools::{
    AiControl, ConnectError, Connection, Credential, Found, NotImported, TOOLS, account,
};
use crate::localserver::{BoxFuture, LocalControl, State};
use crate::screen::Front;
use crate::shell::setup::{ConnectResult, Decision, PastedKey, SETUP_LOCAL_PATH, SETUP_PATH};

const CLAUDE_TOKEN: &str = "sk-ant-oat01-Fictional_Setup_Token";
const CODEX_JSON: &str = r#"{"tokens":{"account_id":"acct-example"}}"#;
const OC_ANTHROPIC: &str = "sk-ant-api03-Fictional-Setup-Key-0001";
const OC_OPENAI: &str = "sk-proj-Fictional-Setup-Key-0001";
const SIGN_IN: &str = "signed in with an account, not an API key";

// --- the fake AI tools ---

#[derive(Default)]
struct FakeAi {
    /// The tools on this computer, with their versions.
    found: Mutex<Vec<(&'static str, Option<&'static str>)>>,
    /// What the next connect of a tool fails with (otherwise it gets the fictional login).
    fail: Mutex<HashMap<String, ConnectError>>,
    connects: Mutex<Vec<String>>,
    cancels: AtomicUsize,
    /// What OpenCode holds: the accounts whose keys it gives (both when empty) and what it lists
    /// as not imported.
    opencode: Mutex<(Vec<&'static str>, Vec<NotImported>)>,
}

impl FakeAi {
    fn fail_next(&self, id: &str, error: ConnectError) {
        self.fail.lock().unwrap().insert(id.to_owned(), error);
    }
    fn opencode_holds(&self, accounts: &[&'static str], not_imported: Vec<NotImported>) {
        *self.opencode.lock().unwrap() = (accounts.to_vec(), not_imported);
    }
}

fn not_imported(name: &str, reason: &str) -> NotImported {
    NotImported {
        name: name.to_owned(),
        reason: reason.to_owned(),
    }
}

impl AiControl for FakeAi {
    fn options(&self) -> BoxFuture<'_, Vec<Found>> {
        Box::pin(async move {
            let found = self.found.lock().unwrap().clone();
            TOOLS
                .iter()
                .map(|t| {
                    let hit = found.iter().find(|(id, _)| *id == t.id);
                    Found {
                        id: t.id,
                        name: t.name,
                        byline: t.byline,
                        found: hit.is_some(),
                        version: hit.and_then(|(_, v)| v.map(str::to_owned)),
                        // Only OpenCode lists models of this computer.
                        local_models: if t.id == "opencode" {
                            vec!["qwen4:latest".to_owned()]
                        } else {
                            Vec::new()
                        },
                    }
                })
                .collect()
        })
    }
    fn connect<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Connection, ConnectError>> {
        Box::pin(async move {
            self.connects.lock().unwrap().push(id.to_owned());
            if let Some(error) = self.fail.lock().unwrap().remove(id) {
                return Err(error);
            }
            let tool = crate::ai_tools::tool(id).ok_or(ConnectError::UnknownTool)?;
            if id == "opencode" {
                let (accounts, not_imported) = self.opencode.lock().unwrap().clone();
                let accounts = if accounts.is_empty() {
                    vec!["opencode-anthropic", "opencode-openai"]
                } else {
                    accounts
                };
                let credentials = accounts
                    .iter()
                    .map(|a| {
                        let (_, account) = account(a).unwrap();
                        let key = if *a == "opencode-anthropic" {
                            OC_ANTHROPIC
                        } else {
                            OC_OPENAI
                        };
                        Credential {
                            tool,
                            account,
                            secret: Secret::new(key.to_owned()),
                        }
                    })
                    .collect();
                return Ok(Connection {
                    tool,
                    credentials,
                    not_imported,
                });
            }
            let secret = if id == "claude" {
                CLAUDE_TOKEN
            } else {
                CODEX_JSON
            };
            Ok(Connection {
                tool,
                credentials: vec![Credential {
                    tool,
                    account: &tool.accounts[0],
                    secret: Secret::new(secret.to_owned()),
                }],
                not_imported: Vec::new(),
            })
        })
    }
    fn cancel(&self) {
        self.cancels.fetch_add(1, Ordering::SeqCst);
    }
}

/// A computer with no Wrapt, and the setup screens in front, where the questions are asked.
fn setup_rig() -> (LocalRig, Arc<FakeAi>) {
    let r = local_rig();
    r.host.show_page(&Page::Start);
    let ai = Arc::new(FakeAi::default());
    *ai.found.lock().unwrap() = vec![
        ("claude", Some("2.1.4")),
        ("codex", Some("0.71.0")),
        ("opencode", Some("2.4.6")),
    ];
    r.shell
        .attach_ai_tools(Arc::clone(&ai) as Arc<dyn AiControl>);
    (r, ai)
}

fn local_id(r: &LocalRig) -> String {
    r.local_entries()[0].id.clone()
}

fn setup_url() -> String {
    format!("{URL}{SETUP_LOCAL_PATH}")
}

/// Connects the tools, answers "What Wrapt includes" and begins with a server that gets ready.
async fn begun(r: &LocalRig, tools: &[&str], plugins: &[&str]) -> String {
    for tool in tools {
        assert!(matches!(
            r.shell.connect_ai_tool(tool).await,
            ConnectResult::Connected { .. }
        ));
    }
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(plugins.iter().map(|p| (*p).to_owned()).collect(), vec![])
        .await
        .unwrap();
    local_id(r)
}

fn step_ids(r: &LocalRig) -> Vec<String> {
    r.shell
        .setup_view()
        .unwrap()
        .steps
        .into_iter()
        .map(|s| s.id)
        .collect()
}

fn step_state(r: &LocalRig, id: &str) -> (&'static str, Option<String>) {
    let view = r.shell.setup_view().unwrap();
    let step = view.steps.into_iter().find(|s| s.id == id).unwrap();
    (step.state, step.reason)
}

// --- the questions, then the start, then the hidden page ---

#[tokio::test]
async fn questions_then_begin_then_ready_load_the_local_page_hidden_with_no_wrapt_in_front() {
    let (r, _) = setup_rig();
    // The questions start nothing.
    let options = r.shell.local_setup_options().await;
    assert_eq!(r.fake.retries() + r.fake.starts(), 0);
    assert!(r.stored().is_none(), "no record before Continue");
    let ids: Vec<&str> = options.tools.iter().map(|t| t.tool.id).collect();
    assert_eq!(ids, ["claude", "codex", "opencode"]);
    assert!(options.tools.iter().all(|t| t.tool.found && !t.connected));
    assert_eq!(options.tools[0].tool.version.as_deref(), Some("2.1.4"));
    assert_eq!(options.word, crate::start::Platform::current().word());

    let id = begun(&r, &["claude"], &["tasks", "notes"]).await;
    assert_eq!(r.fake.retries(), 1, "Continue starts the server");
    assert!(r.stored().unwrap().entry_created);
    // The setup screens draw the start themselves: no page takes their place.
    assert_eq!(r.host.pages(), vec![Page::Start]);
    assert_eq!(r.host.hidden(), vec![(window_label(&id), setup_url())]);
    assert!(r.host.shown().is_empty(), "nothing is shown in front");
    assert_eq!(r.host.front(), Some(Front::Page), "the steps stay in front");
    assert_eq!(r.shell.current_wrapt(), None);
    // The steps that apply, in the page's order.
    assert_eq!(
        step_ids(&r),
        ["account", "worktrees", "ai:claude", "finish"]
    );
    let view = r.shell.setup_view().unwrap();
    assert!(view.loaded);
    assert!(view.steps.iter().all(|s| s.state == "pending"));
    assert_eq!(view.steps[2].name, Some("Claude Code"));
    assert_eq!(
        view.steps.iter().map(|s| s.optional).collect::<Vec<_>>(),
        [false, true, true, false]
    );
    // The starting page reads the same through the local server's state.
    let local = serde_json::to_value(r.shell.local_view()).unwrap();
    assert_eq!(local["setup"]["steps"][0]["id"], "account");
    assert_eq!(local["state"], "ready");
}

#[tokio::test]
async fn take_local_setup_answers_once_and_only_to_the_local_webview() {
    let (r, _) = setup_rig();
    // Codex first: the answers still list the tools in the table's order.
    let id = begun(&r, &["codex", "claude"], &["tasks", "notes", "boards"]).await;
    let other = r
        .shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap()
        .id;
    assert_eq!(r.shell.take_local_setup(&other), None);
    assert_eq!(r.shell.take_local_setup("no-such-entry"), None);
    let taken = r.shell.take_local_setup(&id).unwrap();
    assert_eq!(
        serde_json::to_value(&taken).unwrap(),
        serde_json::json!({
            "plugins": ["tasks", "notes", "boards"],
            "worktreesAcknowledged": true,
            "credentials": [
                {
                    "account": "claude",
                    "tool": "claude",
                    "provider": "anthropic",
                    "credentialType": "claude_oauth_token",
                    "secret": CLAUDE_TOKEN,
                },
                {
                    "account": "codex",
                    "tool": "codex",
                    "provider": "openai",
                    "credentialType": "codex_auth_json",
                    "secret": CODEX_JSON,
                },
            ],
        })
    );
    assert_eq!(r.shell.take_local_setup(&id), None, "once");
    // The logins left the shell's memory with it.
    let options = r.shell.local_setup_options().await;
    assert!(options.tools.iter().all(|t| !t.connected));
    // The steps go on.
    assert!(r.shell.setup_view().unwrap().loaded);
}

#[tokio::test]
async fn nothing_is_handed_out_before_the_page_was_loaded_for_a_setup() {
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    let id = r.entry();
    // A local Wrapt whose setup did not begin in this run: no answers at all.
    assert_eq!(r.shell.take_local_setup(&id), None);
    assert_eq!(r.shell.setup_view(), None);
    assert_eq!(
        r.shell.local_setup_step(&id, "account", "running", None),
        Err(ShellError::NoSetup)
    );
    assert_eq!(r.shell.local_setup_decision(&id), Err(ShellError::NoSetup));
    assert_eq!(
        r.shell.local_setup_done(&id).await,
        Err(ShellError::NoSetup)
    );
    assert!(r.host.navigations().is_empty());
}

#[tokio::test]
async fn worktrees_are_acknowledged_only_by_a_start_card_chosen_in_this_run() {
    let (r, _) = setup_rig();
    // Without "Continue" (which only the Start card's flow reaches) there is nothing to hand
    // out, so nothing says worktrees were acknowledged.
    r.record(false);
    r.fake.emit_ready(URL);
    let id = local_id(&r);
    assert_eq!(r.shell.take_local_setup(&id), None);

    let (r, _) = setup_rig();
    let id = begun(&r, &[], &["tasks"]).await;
    let taken = r.shell.take_local_setup(&id).unwrap();
    assert!(taken.worktrees_acknowledged);
    assert!(taken.credentials.is_empty());
    assert_eq!(step_ids(&r), ["account", "worktrees", "finish"]);
}

// --- the steps and the decisions ---

#[tokio::test]
async fn the_steps_the_page_reports_reach_the_setting_up_page() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["claude"], &["tasks"]).await;
    r.shell
        .local_setup_step(&id, "account", "running", None)
        .unwrap();
    assert_eq!(step_state(&r, "account"), ("running", None));
    r.shell
        .local_setup_step(&id, "account", "done", Some("ignored"))
        .unwrap();
    assert_eq!(step_state(&r, "account"), ("done", None));
    r.shell
        .local_setup_step(
            &id,
            "worktrees",
            "failed",
            Some("Worktrees could not start:\nGit is not installed on this Mac."),
        )
        .unwrap();
    assert_eq!(
        step_state(&r, "worktrees"),
        (
            "failed",
            Some("Worktrees could not start: Git is not installed on this Mac.".into())
        )
    );
    // A failure with no reason still says something.
    r.shell
        .local_setup_step(&id, "ai:claude", "failed", None)
        .unwrap();
    assert_eq!(
        step_state(&r, "ai:claude").1.as_deref(),
        Some("This step did not finish.")
    );
    // Only this setup's steps and the page's states.
    assert_eq!(
        r.shell.local_setup_step(&id, "ai:codex", "running", None),
        Err(ShellError::SetupStep)
    );
    assert_eq!(
        r.shell.local_setup_step(&id, "account", "pending", None),
        Err(ShellError::SetupStep)
    );
    assert_eq!(
        r.shell.local_setup_step(&id, "account", "skipped", None),
        Err(ShellError::SetupRequired)
    );
    r.shell
        .local_setup_step(&id, "ai:claude", "skipped", None)
        .unwrap();
    assert_eq!(step_state(&r, "ai:claude"), ("skipped", None));
    // Another webview reports nothing.
    let other = r
        .shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap()
        .id;
    assert_eq!(
        r.shell.local_setup_step(&other, "finish", "running", None),
        Err(ShellError::NoSetup)
    );
    assert_eq!(step_state(&r, "finish"), ("pending", None));
}

#[tokio::test]
async fn one_decision_is_stored_and_handed_out_once_and_skip_is_refused_for_a_required_step() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["codex"], &["tasks"]).await;
    // Nothing failed: nothing to decide.
    assert_eq!(
        r.shell.decide_local_setup(Decision::Retry),
        Err(ShellError::NoSetup)
    );
    assert_eq!(r.shell.local_setup_decision(&id), Ok("none"));

    // An optional step: both answers.
    r.shell
        .local_setup_step(&id, "worktrees", "failed", Some("Git is missing."))
        .unwrap();
    r.shell.decide_local_setup(Decision::Skip).unwrap();
    assert_eq!(r.shell.local_setup_decision(&id), Ok("skip"));
    assert_eq!(r.shell.local_setup_decision(&id), Ok("none"), "once");
    r.shell
        .local_setup_step(&id, "worktrees", "skipped", None)
        .unwrap();

    // A required step: only Try again.
    for required in ["account", "finish"] {
        r.shell
            .local_setup_step(
                &id,
                required,
                "failed",
                Some("The server stopped answering."),
            )
            .unwrap();
        assert_eq!(
            r.shell.decide_local_setup(Decision::Skip),
            Err(ShellError::SetupRequired),
            "{required}"
        );
        assert_eq!(r.shell.local_setup_decision(&id), Ok("none"));
        r.shell.decide_local_setup(Decision::Retry).unwrap();
        assert_eq!(r.shell.local_setup_decision(&id), Ok("retry"));
        r.shell
            .local_setup_step(&id, required, "done", None)
            .unwrap();
    }

    // A decision the page never took is not carried over to the next failure.
    r.shell
        .local_setup_step(&id, "ai:codex", "failed", None)
        .unwrap();
    r.shell.decide_local_setup(Decision::Retry).unwrap();
    r.shell
        .local_setup_step(&id, "ai:codex", "failed", None)
        .unwrap();
    assert_eq!(r.shell.local_setup_decision(&id), Ok("none"));
    // Another webview cannot read the decision.
    assert_eq!(
        r.shell.local_setup_decision("no-such-entry"),
        Err(ShellError::NoSetup)
    );
}

// --- the end ---

#[tokio::test]
async fn done_goes_on_to_the_first_project_hidden_and_continue_brings_it_to_the_front() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["claude"], &["tasks"]).await;
    assert_eq!(
        r.shell.open_local_setup().await,
        Err(ShellError::NoSetup),
        "there is nothing to open before the end"
    );
    r.shell.take_local_setup(&id).unwrap();
    r.shell.local_setup_done(&id).await.unwrap();
    // The page goes on where it is; the list stays in front and offers Continue.
    let project = (window_label(&id), format!("{URL}{SETUP_PATH}"));
    assert_eq!(r.host.shown(), vec![project]);
    assert!(r.host.navigations().is_empty(), "the front is not taken");
    assert_eq!(r.host.front(), Some(Front::Page));
    let view = r.shell.setup_view().unwrap();
    assert!(view.loaded && view.finished);
    // Nothing more is handed out or taken from the page.
    assert_eq!(r.shell.take_local_setup(&id), None);
    assert_eq!(
        r.shell.local_setup_step(&id, "finish", "running", None),
        Err(ShellError::NoSetup)
    );
    assert_eq!(
        r.shell.local_setup_done(&id).await,
        Err(ShellError::NoSetup)
    );
    // Continue: the same page as it is, and the setup is over.
    r.shell.open_local_setup().await.unwrap();
    assert_eq!(r.host.front(), Some(Front::Wrapt(id.clone())));
    assert!(
        r.host.navigations().iter().all(|(_, _, loads)| !loads),
        "it is not loaded again: its first project is open"
    );
    assert_eq!(r.shell.setup_view(), None);
    assert_eq!(r.shell.open_local_setup().await, Err(ShellError::NoSetup));
}

#[tokio::test]
async fn only_the_local_webview_can_end_the_setup() {
    let (r, _) = setup_rig();
    let id = begun(&r, &[], &["tasks"]).await;
    let other = r
        .shell
        .add_instance("Work", "https://work.example")
        .await
        .unwrap()
        .id;
    assert_eq!(
        r.shell.local_setup_done(&other).await,
        Err(ShellError::NoSetup)
    );
    assert!(r.host.shown().is_empty());
    assert!(!r.shell.setup_view().unwrap().finished, "the setup goes on");
    assert_eq!(r.shell.local_setup_done(&id).await, Ok(()));
}

#[tokio::test]
async fn the_end_of_setup_never_takes_the_front_and_the_list_opens_the_wrapt_too() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["claude"], &["tasks"]).await;
    // The person asked for the list while the setup ran.
    r.shell.show_switcher();
    r.shell.take_local_setup(&id).unwrap();
    r.shell.local_setup_done(&id).await.unwrap();
    assert!(r.host.navigations().is_empty(), "the front is not taken");
    assert_eq!(r.host.front(), Some(Front::Page));
    assert_eq!(r.host.pages().last(), Some(&Page::Picker));
    // Opened from the list instead of Continue: the setup is over just the same.
    r.shell.open_instance(&id, None).await.unwrap();
    assert_eq!(r.host.front(), Some(Front::Wrapt(id)));
    assert_eq!(r.shell.setup_view(), None);
}

#[tokio::test]
async fn a_pasted_opencode_key_is_handed_over_once_and_only_where_connect_got_none() {
    let key = |account: &str, secret: &str| PastedKey {
        account: account.to_owned(),
        secret: secret.to_owned(),
    };
    let (r, _) = setup_rig();
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(
            vec!["tasks".into()],
            vec![
                key("opencode-anthropic", OC_ANTHROPIC),
                key("opencode-anthropic", "sk-ant-api03-Another"),
                // Not OpenCode's, unknown, empty and not a key.
                key("claude", CLAUDE_TOKEN),
                key("gemini", "x"),
                key("opencode-openai", ""),
                key("opencode-openai", "two words"),
            ],
        )
        .await
        .unwrap();
    assert_eq!(
        step_ids(&r),
        ["account", "worktrees", "ai:opencode-anthropic", "finish"]
    );
    let taken = r.shell.take_local_setup(&local_id(&r)).unwrap();
    assert_eq!(taken.credentials.len(), 1);
    assert_eq!(taken.credentials[0].secret, OC_ANTHROPIC);

    // Connect copied OpenCode's own keys: they win.
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("opencode").await;
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(vec![], vec![key("opencode-openai", "sk-proj-Pasted")])
        .await
        .unwrap();
    let taken = r.shell.take_local_setup(&local_id(&r)).unwrap();
    let secrets: Vec<&str> = taken
        .credentials
        .iter()
        .map(|c| c.secret.as_str())
        .collect();
    assert_eq!(secrets, [OC_ANTHROPIC, OC_OPENAI]);
}

#[tokio::test]
async fn a_navigation_while_the_server_starts_gives_the_setup_up() {
    let (r, ai) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    // The list is asked for while "Setting up" is shown, before the server is ready.
    let shell = Arc::clone(&r.shell);
    r.host.before_commit(move || shell.show_switcher());
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    assert!(r.host.hidden().is_empty(), "no page loads for it");
    assert_eq!(r.shell.setup_view(), None);
    let id = local_id(&r);
    assert_eq!(r.shell.take_local_setup(&id), None);
    // Its logins are dropped with it.
    let options = r.shell.local_setup_options().await;
    assert!(options.tools.iter().all(|t| !t.connected));
    assert_eq!(ai.connects.lock().unwrap().len(), 1);
}

/// Tauri sends a command again by `postMessage` when its request is cut off, and the "Setting up"
/// page that Continue brings cuts Continue's own request off: the same Continue arrives twice
/// while the server starts. Found in the owner's run of 2026-12-09: either the window stayed on
/// "Opening Wrapt on this Mac", or the browser's setup asked everything again.
#[tokio::test]
async fn continue_sent_twice_while_the_server_starts_sets_up_once_with_its_answers() {
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    r.fake.hold();
    r.fake.script(Script::Ready(URL));
    let (first, second, ()) = tokio::join!(
        r.shell
            .begin_local_setup(vec!["tasks".into(), "notes".into()], vec![]),
        r.shell
            .begin_local_setup(vec!["tasks".into(), "notes".into()], vec![]),
        release_once_waiting(&r),
    );
    first.unwrap();
    second.unwrap();
    assert_set_up_once(&r, &["tasks", "notes"]);
}

/// The same for "Try again" on the failed page after a start that failed: the page it leaves for
/// cuts its request off too.
#[tokio::test]
async fn try_again_sent_twice_after_a_failed_start_keeps_the_setup() {
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    r.fake.script(Script::Fail(failed("server_failed")));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    r.fake.set_state(State::Stopped);
    r.fake.hold();
    r.fake.script(Script::Ready(URL));
    let (first, second, ()) = tokio::join!(
        r.shell.retry_local_server(),
        r.shell.retry_local_server(),
        release_once_waiting(&r),
    );
    first.unwrap();
    second.unwrap();
    assert_set_up_once(&r, &["tasks"]);
}

/// Lets every request that is coming reach the held start, then releases it.
async fn release_once_waiting(r: &LocalRig) {
    while r.fake.waited() == 0 {
        tokio::task::yield_now().await;
    }
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    r.fake.release();
}

/// One start, the local page loaded hidden once, no Wrapt in front, and the answers there for it.
fn assert_set_up_once(r: &LocalRig, plugins: &[&str]) {
    let id = local_id(r);
    assert_eq!(r.host.hidden(), vec![(window_label(&id), setup_url())]);
    assert!(
        r.host.shown().is_empty(),
        "no Wrapt and no browser setup in front"
    );
    assert_eq!(r.host.front(), Some(Front::Page), "the steps stay in front");
    assert!(r.shell.setup_view().is_some_and(|v| v.loaded));
    let taken = r
        .shell
        .take_local_setup(&id)
        .expect("the answers wait for the page");
    assert_eq!(taken.plugins, plugins);
    assert_eq!(taken.credentials.len(), 1);
}

// --- failures on the way ---

#[tokio::test]
async fn a_start_that_fails_keeps_the_answers_and_try_again_goes_on_with_them() {
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    r.fake.script(Script::Fail(failed("server_failed")));
    r.shell
        .begin_local_setup(vec!["tasks".into(), "notes".into()], vec![])
        .await
        .unwrap();
    assert_eq!(
        r.host.pages(),
        vec![Page::Start],
        "the list says why it failed"
    );
    assert!(r.host.hidden().is_empty());
    let view = r.shell.setup_view().unwrap();
    assert!(!view.loaded, "the steps wait for the server");
    // "Try again" on the failed page.
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    r.shell.retry_local_server().await.unwrap();
    let id = local_id(&r);
    assert_eq!(r.host.hidden(), vec![(window_label(&id), setup_url())]);
    let taken = r.shell.take_local_setup(&id).unwrap();
    assert_eq!(taken.plugins, ["tasks", "notes"]);
    assert_eq!(taken.credentials.len(), 1);
    assert!(r.host.shown().is_empty());
}

#[tokio::test]
async fn a_page_that_cannot_be_made_gives_the_setup_up_and_says_so() {
    let (r, _) = setup_rig();
    r.host.set_fail_hidden(true);
    begun(&r, &["claude"], &["tasks"]).await;
    assert_eq!(
        r.host.pages(),
        vec![Page::Start, Page::Notice(Notice::OpenFailed)]
    );
    assert_eq!(r.shell.setup_view(), None);
    assert!(
        r.shell
            .local_setup_options()
            .await
            .tools
            .iter()
            .all(|t| !t.connected)
    );
}

#[tokio::test]
async fn continue_where_no_local_server_can_run_keeps_the_logins_for_the_page() {
    let (r, _) = setup_rig();
    r.shell.connect_ai_tool("codex").await;
    r.fake.set_available(false);
    assert_eq!(
        r.shell
            .begin_local_setup(vec!["tasks".into()], vec![])
            .await,
        Err(ShellError::LocalUnavailable)
    );
    assert_eq!(r.shell.setup_view(), None);
    assert!(r.stored().is_none());
    let options = r.shell.local_setup_options().await;
    assert!(options.tools[1].connected);
}

#[tokio::test]
async fn a_second_continue_while_the_page_runs_is_refused() {
    let (r, _) = setup_rig();
    begun(&r, &[], &["tasks"]).await;
    assert_eq!(
        r.shell
            .begin_local_setup(vec!["tasks".into()], vec![])
            .await,
        Err(ShellError::SetupRunning)
    );
    assert_eq!(r.host.hidden().len(), 1);
}

#[tokio::test]
async fn plugin_answers_are_plain_ids_each_once() {
    let (r, _) = setup_rig();
    let id = begun(&r, &[], &["tasks", "tasks", "<script>", "web-analytics"]).await;
    assert_eq!(
        r.shell.take_local_setup(&id).unwrap().plugins,
        ["tasks", "web-analytics"]
    );
}

// --- Connect ---

#[tokio::test]
async fn connect_keeps_the_login_in_memory_and_says_only_how_it_went() {
    let (r, ai) = setup_rig();
    assert_eq!(
        r.shell.connect_ai_tool("claude").await,
        ConnectResult::Connected {
            imported: vec!["Claude Code"],
            not_imported: vec![],
        }
    );
    let options = r.shell.local_setup_options().await;
    assert!(options.tools[0].connected);
    assert!(!options.tools[1].connected);
    // Nothing reached the disk of the app.
    for entry in std::fs::read_dir(r.dir.path()).unwrap() {
        let path = entry.unwrap().path();
        if path.is_file() {
            let text = std::fs::read_to_string(&path).unwrap_or_default();
            assert!(!text.contains(CLAUDE_TOKEN), "{}", path.display());
        }
    }
    // A failure says why in words, with the tool's last line, and keeps nothing.
    ai.fail_next(
        "codex",
        ConnectError::NoCredential {
            last_line: "Error: login failed".into(),
        },
    );
    assert_eq!(
        r.shell.connect_ai_tool("codex").await,
        ConnectResult::Failed {
            code: "no_credential",
            message: "Codex stopped before it gave Wrapt a login.".into(),
            detail: Some("Error: login failed".into()),
            not_imported: vec![],
        }
    );
    assert!(!r.shell.local_setup_options().await.tools[1].connected);
    ai.fail_next("codex", ConnectError::Cancelled);
    assert_eq!(
        r.shell.connect_ai_tool("codex").await,
        ConnectResult::Cancelled
    );
    r.shell.cancel_ai_connect();
    assert_eq!(ai.cancels.load(Ordering::SeqCst), 1);
    // Connecting again replaces the login.
    assert!(matches!(
        r.shell.connect_ai_tool("claude").await,
        ConnectResult::Connected { .. }
    ));
    assert_eq!(
        r.shell
            .local_setup_options()
            .await
            .tools
            .iter()
            .filter(|t| t.connected)
            .count(),
        1
    );
}

#[tokio::test]
async fn without_the_ai_tools_nothing_is_found_and_connect_fails() {
    let r = local_rig();
    let options = r.shell.local_setup_options().await;
    assert_eq!(options.tools.len(), TOOLS.len());
    assert!(options.tools.iter().all(|t| !t.tool.found));
    assert!(matches!(
        r.shell.connect_ai_tool("claude").await,
        ConnectResult::Failed {
            code: "not_found",
            ..
        }
    ));
    r.shell.cancel_ai_connect();
}

// --- OpenCode (OV3b-1) ---

#[tokio::test]
async fn opencode_connects_with_its_keys_and_says_what_it_did_not_import() {
    let (r, ai) = setup_rig();
    ai.opencode_holds(
        &["opencode-anthropic"],
        vec![not_imported("OpenAI", SIGN_IN)],
    );
    let result = r.shell.connect_ai_tool("opencode").await;
    assert_eq!(
        serde_json::to_value(&result).unwrap(),
        serde_json::json!({
            "result": "connected",
            "imported": ["your Anthropic API key"],
            "notImported": [{ "name": "OpenAI", "reason": SIGN_IN }],
        })
    );
    let options = serde_json::to_value(r.shell.local_setup_options().await).unwrap();
    assert_eq!(
        options["tools"][2],
        serde_json::json!({
            "id": "opencode",
            "name": "OpenCode",
            "byline": "with API keys",
            "found": true,
            "version": "2.4.6",
            "localModels": ["qwen4:latest"],
            "connected": true,
            "imported": ["your Anthropic API key"],
            "notImported": [{ "name": "OpenAI", "reason": SIGN_IN }],
            "failure": null,
        })
    );
    assert!(!options.to_string().contains(OC_ANTHROPIC), "no key leaves");
    // Connecting again replaces both the keys and the list.
    ai.opencode_holds(&[], vec![]);
    assert_eq!(
        r.shell.connect_ai_tool("opencode").await,
        ConnectResult::Connected {
            imported: vec!["your Anthropic API key", "your OpenAI API key"],
            not_imported: vec![],
        }
    );
    let options = r.shell.local_setup_options().await;
    assert_eq!(
        options.tools[2].imported,
        ["your Anthropic API key", "your OpenAI API key"]
    );
    assert!(options.tools[2].not_imported.is_empty());
}

#[tokio::test]
async fn each_opencode_key_is_its_own_step_and_names_its_account_in_the_hand_off() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["opencode", "claude"], &["tasks"]).await;
    assert_eq!(
        step_ids(&r),
        [
            "account",
            "worktrees",
            "ai:claude",
            "ai:opencode-anthropic",
            "ai:opencode-openai",
            "finish",
        ]
    );
    let view = r.shell.setup_view().unwrap();
    assert_eq!(
        view.steps[2..5].iter().map(|s| s.name).collect::<Vec<_>>(),
        [
            Some("Claude Code"),
            Some("your Anthropic API key"),
            Some("your OpenAI API key"),
        ]
    );
    assert!(view.steps[2..5].iter().all(|s| s.optional));
    let taken = serde_json::to_value(r.shell.take_local_setup(&id).unwrap()).unwrap();
    assert_eq!(
        taken["credentials"],
        serde_json::json!([
            {
                "account": "claude",
                "tool": "claude",
                "provider": "anthropic",
                "credentialType": "claude_oauth_token",
                "secret": CLAUDE_TOKEN,
            },
            {
                "account": "opencode-anthropic",
                "tool": "opencode",
                "provider": "anthropic_api",
                "credentialType": "anthropic_api_key",
                "secret": OC_ANTHROPIC,
            },
            {
                "account": "opencode-openai",
                "tool": "opencode",
                "provider": "openai_api",
                "credentialType": "openai_api_key",
                "secret": OC_OPENAI,
            },
        ])
    );
    // A refused key fails its own step, and it can be left out like any AI step.
    r.shell
        .local_setup_step(
            &id,
            "ai:opencode-openai",
            "failed",
            Some("The provider did not accept that credential."),
        )
        .unwrap();
    r.shell.decide_local_setup(Decision::Skip).unwrap();
    assert_eq!(r.shell.local_setup_decision(&id), Ok("skip"));
    r.shell
        .local_setup_step(&id, "ai:opencode-openai", "skipped", None)
        .unwrap();
    assert_eq!(step_state(&r, "ai:opencode-openai"), ("skipped", None));
}

#[tokio::test]
async fn opencode_connected_again_after_a_failed_start_replaces_both_of_its_keys() {
    let (r, ai) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    r.shell.connect_ai_tool("opencode").await;
    r.fake.script(Script::Fail(failed("server_failed")));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    // Back to the AI page: OpenCode now holds only its Anthropic key.
    ai.opencode_holds(
        &["opencode-anthropic"],
        vec![not_imported("OpenAI", SIGN_IN)],
    );
    r.shell.connect_ai_tool("opencode").await;
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    let id = local_id(&r);
    let accounts: Vec<&str> = r
        .shell
        .take_local_setup(&id)
        .unwrap()
        .credentials
        .iter()
        .map(|c| c.account)
        .collect();
    assert_eq!(accounts, ["claude", "opencode-anthropic"]);
    assert_eq!(
        step_ids(&r),
        [
            "account",
            "worktrees",
            "ai:claude",
            "ai:opencode-anthropic",
            "finish"
        ]
    );
}

/// OpenCode that now holds no usable key drops the keys copied before a
/// start that failed, so the setup never sends keys the page shows as not connected.
#[tokio::test]
async fn opencode_with_no_key_after_a_failed_start_drops_the_keys_it_gave_before() {
    let (r, ai) = setup_rig();
    r.shell.connect_ai_tool("claude").await;
    r.shell.connect_ai_tool("opencode").await;
    r.fake.script(Script::Fail(failed("server_failed")));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    // Back on the AI page, OpenCode no longer holds a key.
    ai.fail_next(
        "opencode",
        ConnectError::NoApiKey {
            not_imported: vec![not_imported("OpenAI", SIGN_IN)],
        },
    );
    assert!(matches!(
        r.shell.connect_ai_tool("opencode").await,
        ConnectResult::Failed {
            code: "no_api_key",
            ..
        }
    ));
    // "Try again" on the failed page goes on with the answers as they are now.
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    r.shell.retry_local_server().await.unwrap();
    assert_eq!(
        step_ids(&r),
        ["account", "worktrees", "ai:claude", "finish"]
    );
    let id = local_id(&r);
    let taken = r.shell.take_local_setup(&id).unwrap();
    let accounts: Vec<&str> = taken.credentials.iter().map(|c| c.account).collect();
    assert_eq!(accounts, ["claude"]);
    assert!(
        !format!("{taken:?}").contains(OC_ANTHROPIC),
        "no OpenCode key is sent"
    );
}

/// The same through Continue on the AI page, which begins the setup again.
#[tokio::test]
async fn opencode_with_no_key_then_continue_sends_no_opencode_key() {
    let (r, ai) = setup_rig();
    r.shell.connect_ai_tool("opencode").await;
    r.fake.script(Script::Fail(failed("server_failed")));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    ai.fail_next(
        "opencode",
        ConnectError::NoApiKey {
            not_imported: vec![],
        },
    );
    r.shell.connect_ai_tool("opencode").await;
    r.fake.set_state(State::Stopped);
    r.fake.script(Script::Ready(URL));
    r.shell
        .begin_local_setup(vec!["tasks".into()], vec![])
        .await
        .unwrap();
    assert_eq!(step_ids(&r), ["account", "worktrees", "finish"]);
    let id = local_id(&r);
    assert!(
        r.shell
            .take_local_setup(&id)
            .unwrap()
            .credentials
            .is_empty()
    );
}

#[tokio::test]
async fn the_last_outcome_of_a_connect_survives_back_and_forward_with_no_secret() {
    let (r, ai) = setup_rig();
    // No key: the reason and what OpenCode holds instead.
    ai.fail_next(
        "opencode",
        ConnectError::NoApiKey {
            not_imported: vec![not_imported("OpenAI", SIGN_IN)],
        },
    );
    assert_eq!(
        serde_json::to_value(r.shell.connect_ai_tool("opencode").await).unwrap(),
        serde_json::json!({
            "result": "failed",
            "code": "no_api_key",
            "message": "OpenCode has no Anthropic or OpenAI API key stored.",
            "detail": null,
            "notImported": [{ "name": "OpenAI", "reason": SIGN_IN }],
        })
    );
    let options = serde_json::to_value(r.shell.local_setup_options().await).unwrap();
    assert_eq!(options["tools"][2]["connected"], false);
    assert_eq!(
        options["tools"][2]["failure"],
        serde_json::json!({
            "code": "no_api_key",
            "message": "OpenCode has no Anthropic or OpenAI API key stored.",
            "detail": null,
        })
    );
    assert_eq!(
        options["tools"][2]["notImported"],
        serde_json::json!([{ "name": "OpenAI", "reason": SIGN_IN }])
    );
    // The reader failed: its redacted line comes back too.
    ai.fail_next(
        "opencode",
        ConnectError::ReadFailed {
            last_line: "Error: database is locked".into(),
        },
    );
    r.shell.connect_ai_tool("opencode").await;
    let tools = r.shell.local_setup_options().await.tools;
    let failure = serde_json::to_value(&tools[2].failure).unwrap();
    assert_eq!(
        failure,
        serde_json::json!({
            "code": "read_failed",
            "message": "OpenCode could not list its logins.",
            "detail": "Error: database is locked",
        })
    );
    assert!(tools[2].not_imported.is_empty());
    // Cancel leaves the earlier outcome.
    ai.fail_next("opencode", ConnectError::Cancelled);
    assert_eq!(
        r.shell.connect_ai_tool("opencode").await,
        ConnectResult::Cancelled
    );
    let tools = r.shell.local_setup_options().await.tools;
    assert_eq!(
        serde_json::to_value(&tools[2].failure).unwrap()["code"],
        "read_failed"
    );
    // A later connect clears it.
    r.shell.connect_ai_tool("opencode").await;
    let tools = r.shell.local_setup_options().await.tools;
    assert!(tools[2].connected && tools[2].failure.is_none());
    // Claude Code's failure is kept the same way.
    ai.fail_next(
        "claude",
        ConnectError::NoCredential {
            last_line: "Error: sign-in was cancelled".into(),
        },
    );
    r.shell.connect_ai_tool("claude").await;
    let tools = serde_json::to_value(r.shell.local_setup_options().await.tools).unwrap();
    assert_eq!(
        tools[0]["failure"],
        serde_json::json!({
            "code": "no_credential",
            "message": "Claude Code stopped before it gave Wrapt a login.",
            "detail": "Error: sign-in was cancelled",
        })
    );
    assert!(!tools.to_string().contains(OC_ANTHROPIC));
}

#[tokio::test]
async fn opencode_failures_say_what_happened_in_its_words() {
    let (r, ai) = setup_rig();
    let cases = [
        (
            ConnectError::UnknownVersion,
            "unknown_version",
            "Wrapt could not read OpenCode's version, so it read no keys. Check that `opencode --version` works, then try again.",
        ),
        (
            ConnectError::TimedOut,
            "timed_out",
            "OpenCode did not answer within 30 seconds.",
        ),
        (
            ConnectError::NotFound,
            "not_found",
            &format!(
                "OpenCode is not on {}.",
                crate::start::Platform::current().word()
            ),
        ),
    ];
    for (error, code, message) in cases {
        ai.fail_next("opencode", error);
        let ConnectResult::Failed {
            code: got,
            message: said,
            ..
        } = r.shell.connect_ai_tool("opencode").await
        else {
            panic!("{code} did not fail");
        };
        assert_eq!((got, said.as_str()), (code, message));
    }
}

// --- a restart, and the other choices on Start ---

#[tokio::test]
async fn a_restart_drops_the_answers_and_the_local_wrapt_opens_plainly() {
    let (r, _) = setup_rig();
    let id = begun(&r, &["claude"], &["tasks"]).await;
    // The app quits before the page took anything; the same data folder opens again.
    let store = InstanceStore::open(r.dir.path().join("instances.json")).unwrap();
    let again = Arc::new(Shell::new(
        r.api.clone(),
        SharedTokens(Arc::clone(&r.tokens)),
        r.host.clone(),
        store,
        r.dir.path().to_path_buf(),
        SHELL_VERSION,
        Box::new(|| 2000),
    ));
    let fake = super::local::FakeLocal::new();
    fake.set_state(State::Ready { url: URL.into() });
    again.attach_local_server(Arc::clone(&fake) as Arc<dyn LocalControl>);
    again.attach_ai_tools(Arc::new(FakeAi::default()) as Arc<dyn AiControl>);
    assert_eq!(again.take_local_setup(&id), None);
    assert_eq!(again.setup_view(), None);
    assert!(
        again
            .local_setup_options()
            .await
            .tools
            .iter()
            .all(|t| !t.connected)
    );
    // Opening it shows the Wrapt itself, whose web wizard finishes the setup (D7).
    let hidden = r.host.hidden().len();
    assert_eq!(again.open_instance(&id, None).await, Ok(Opened::Shown));
    assert_eq!(r.host.hidden().len(), hidden, "no hidden load");
    assert_eq!(r.host.front(), Some(Front::Wrapt(id)));
}

#[tokio::test]
async fn start_then_join_starts_nothing() {
    let (r, ai) = setup_rig();
    let joined = r.shell.join_instance("https://work.example").await.unwrap();
    assert_eq!(joined, Joined::Opened { shown: true });
    assert_eq!(r.fake.starts(), 0);
    assert_eq!(r.fake.retries(), 0);
    assert!(r.stored().is_none(), "no local Wrapt is set up");
    assert!(r.local_entries().is_empty());
    assert!(r.host.hidden().is_empty());
    assert_eq!(r.shell.setup_view(), None);
    assert!(ai.connects.lock().unwrap().is_empty());
}
