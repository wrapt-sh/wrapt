//! The Tauri commands. Thin: each checks which webview asks, then calls the shell.
//!
//! The picker commands exist for the shell's local `shell` webview only (its static capability);
//! the four remote commands for instance webviews only (a runtime capability per webview); the
//! four of the local setup page for the webview of the Wrapt on this computer only (its runtime
//! capability adds them). The webview label is checked here as well, so a capability mistake
//! would still not expose a command. All of them share the one app window (OS3h-2), so the window
//! says nothing.

use std::sync::Arc;

use serde::Serialize;
use tauri::{State, Webview};

use crate::app::AppShell;
use crate::capabilities::SHELL_LABEL;
use crate::moved::MovedView;
use crate::nav::instance_id_of;
use crate::notify::badge_value;
use crate::runnermode::RunnerView;
use crate::shell::setup::{Decision, PastedKey};
use crate::shell::{
    ConnectResult, InstanceView, Joined, LocalOpen, LocalView, SetupOptions, TakenSetup,
};
use crate::start::StartOptions;

type Shell<'a> = State<'a, Arc<AppShell>>;

const NOT_HERE: &str = "this command is not available here";

fn require_shell(webview: &Webview) -> Result<(), String> {
    if webview.label() == SHELL_LABEL {
        Ok(())
    } else {
        Err(NOT_HERE.to_owned())
    }
}

fn require_instance_webview(webview: &Webview) -> Result<(), String> {
    if instance_id_of(webview.label()).is_some() {
        Ok(())
    } else {
        Err(NOT_HERE.to_owned())
    }
}

/// The entry id of the calling webview when it is the webview of the Wrapt on this computer.
fn require_local_webview(webview: &Webview, shell: &AppShell) -> Result<String, String> {
    instance_id_of(webview.label())
        .filter(|id| shell.is_local_instance(id))
        .map(str::to_owned)
        .ok_or_else(|| NOT_HERE.to_owned())
}

#[tauri::command]
pub fn list_instances(webview: Webview, shell: Shell<'_>) -> Result<Vec<InstanceView>, String> {
    require_shell(&webview)?;
    Ok(shell.list_instances())
}

/// What the Start page shows on this computer. Local pages only.
#[tauri::command]
pub async fn start_options(webview: Webview, shell: Shell<'_>) -> Result<StartOptions, String> {
    require_shell(&webview)?;
    shell.refresh_runner().await;
    Ok(shell.start_options())
}

/// What the runner page shows: the steps while it is set up, then its pairing or state. A Mac
/// reads the VM on every call; `refresh` asks the runner itself where that needs the
/// administrator's password (Linux). Local pages only.
#[tauri::command]
pub async fn runner_state(
    webview: Webview,
    shell: Shell<'_>,
    refresh: Option<bool>,
) -> Result<RunnerView, String> {
    require_shell(&webview)?;
    shell
        .runner_view(refresh.unwrap_or(false))
        .await
        .map_err(|e| e.to_string())
}

/// "Use this computer as a runner" and "Start runner": sets the runner up (or starts it again)
/// in the background; the page follows `runner_state`. Local pages only.
#[tauri::command]
pub async fn runner_prepare(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.runner_prepare().await.map_err(|e| e.to_string())
}

/// "Stop runner". Local pages only.
#[tauri::command]
pub async fn runner_stop(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.runner_stop().await.map_err(|e| e.to_string())
}

/// "Remove runner": refused unless the caller says it was confirmed. Local pages only.
#[tauri::command]
pub async fn runner_remove(
    webview: Webview,
    shell: Shell<'_>,
    confirmed: bool,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .runner_remove(confirmed)
        .await
        .map_err(|e| e.to_string())
}

/// "Get Lima": opens Lima's page in the system browser (a fixed address). Local pages only.
#[tauri::command]
pub fn runner_open_lima(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.runner_open_lima().map_err(|e| e.to_string())
}

/// "Join an existing Wrapt": an invite link or an address, checked, added or reused, and opened
/// (an invite link in the system browser, with "Sign in" to follow). Local pages only.
#[tauri::command]
pub async fn join_instance(
    webview: Webview,
    shell: Shell<'_>,
    input: String,
) -> Result<Joined, String> {
    require_shell(&webview)?;
    shell.join_instance(&input).await.map_err(|e| e.to_string())
}

/// "Change address": gives the entry another address (it keeps its id and name; its sign-in at
/// the old address ends). Local pages only.
#[tauri::command]
pub async fn repoint_instance(
    webview: Webview,
    shell: Shell<'_>,
    id: String,
    address: String,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .repoint_instance(&id, &address)
        .await
        .map_err(|e| e.to_string())
}

/// Asks an entry's address whether Wrapt moved (OV4g): `null` unless it answers "moved" with an
/// address the app accepts. Read only; the picker offers the re-point and the person clicks.
/// Local pages only.
#[tauri::command]
pub async fn moved_instance(
    webview: Webview,
    shell: Shell<'_>,
    id: String,
) -> Result<Option<MovedView>, String> {
    require_shell(&webview)?;
    shell.moved_of(&id).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn remove_instance(webview: Webview, shell: Shell<'_>, id: String) -> Result<(), String> {
    require_shell(&webview)?;
    shell.remove_instance(&id).await.map_err(|e| e.to_string())
}

/// Signs out of one instance (OS3i-2): revokes the desktop token, deletes it and wipes the
/// instance's web data. Picker only.
#[tauri::command]
pub async fn sign_out(webview: Webview, shell: Shell<'_>, id: String) -> Result<(), String> {
    require_shell(&webview)?;
    shell.sign_out(&id).await.map_err(|e| e.to_string())
}

/// What the starting and failed pages show: the state of the local server. Local pages only.
#[tauri::command]
pub fn local_server_state(webview: Webview, shell: Shell<'_>) -> Result<LocalView, String> {
    require_shell(&webview)?;
    Ok(shell.local_view())
}

/// The Start choice: sets up the local server, starts it and opens it when it is ready.
#[tauri::command]
pub async fn start_local_server(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.start_local_server().await.map_err(|e| e.to_string())
}

/// "Try again" on the failed page: starts the local server afresh.
#[tauri::command]
pub async fn retry_local_server(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.retry_local_server().await.map_err(|e| e.to_string())
}

/// "Remove Wrapt on this Mac": stops the server and deletes its data. Refused unless the
/// caller says it was confirmed.
#[tauri::command]
pub async fn remove_local_server(
    webview: Webview,
    shell: Shell<'_>,
    confirmed: bool,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .remove_local_server(confirmed)
        .await
        .map_err(|e| e.to_string())
}

/// The failed page's buttons that open the PostgreSQL download page, the local address or the
/// log folder (a fixed list; the page passes no URL and no path).
#[tauri::command]
pub fn local_server_open(
    webview: Webview,
    shell: Shell<'_>,
    what: LocalOpen,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell.local_server_open(what).map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn open_instance(webview: Webview, shell: Shell<'_>, id: String) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .open_instance(&id, None)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn start_sign_in(webview: Webview, shell: Shell<'_>, id: String) -> Result<(), String> {
    require_shell(&webview)?;
    shell.start_sign_in(&id).await.map_err(|e| e.to_string())
}

#[tauri::command]
pub fn app_version(webview: Webview, shell: Shell<'_>) -> Result<String, String> {
    require_shell(&webview)?;
    Ok(shell.version().to_owned())
}

/// A link on the setup screens (the page where a provider's keys are made): opened in the system
/// browser, under the same rule as `open_external`. Local pages only.
#[tauri::command]
pub fn open_setup_link(webview: Webview, shell: Shell<'_>, url: String) -> Result<(), String> {
    require_shell(&webview)?;
    shell.open_external(&url).map_err(|e| e.to_string())
}

/// Remote: opens an `https` or loopback `http` URL in the system browser.
#[tauri::command]
pub fn open_external(webview: Webview, shell: Shell<'_>, url: String) -> Result<(), String> {
    require_instance_webview(&webview)?;
    shell.open_external(&url).map_err(|e| e.to_string())
}

/// Remote: validates a badge count (0 to 9999). The shell owns the platform badge (OS3i: the sum
/// of every instance's unread count), so this no longer sets it: one source of truth.
#[tauri::command]
pub fn set_badge(webview: Webview, count: u32) -> Result<(), String> {
    require_instance_webview(&webview)?;
    badge_value(count).map_err(|e| e.to_string())?;
    Ok(())
}

#[derive(Serialize)]
pub struct DesktopInfo {
    desktop: bool,
    version: String,
    /// The app has `show_switcher` (OS3h-2). Absent in earlier builds, which the web app reads
    /// as "no switcher": it is served to whatever desktop version a person runs.
    switcher: bool,
}

/// Remote: lets the web app know it runs inside the desktop shell, and what the shell offers.
#[tauri::command]
pub fn desktop_info(webview: Webview, shell: Shell<'_>) -> Result<DesktopInfo, String> {
    require_instance_webview(&webview)?;
    Ok(DesktopInfo {
        desktop: true,
        version: shell.version().to_owned(),
        switcher: true,
    })
}

/// Remote: the account menu's "Switch Wrapt…". Shows the Wrapt list in the window; the page
/// asking stays loaded behind it. It takes nothing and answers nothing, so a page learns nothing
/// about the other Wrapts.
#[tauri::command]
pub fn show_switcher(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_instance_webview(&webview)?;
    shell.show_switcher();
    Ok(())
}

/// The list's "Back": the Wrapt behind it comes back as it was. `false` when none is loaded.
#[tauri::command]
pub fn show_current(webview: Webview, shell: Shell<'_>) -> Result<bool, String> {
    require_shell(&webview)?;
    Ok(shell.show_current())
}

/// The AI page: the AI tools this computer has, and which Connect got a login for. Local pages
/// only.
#[tauri::command]
pub async fn local_setup_options(
    webview: Webview,
    shell: Shell<'_>,
) -> Result<SetupOptions, String> {
    require_shell(&webview)?;
    Ok(shell.local_setup_options().await)
}

/// "Connect" on the AI page: runs the tool's own sign-in for Wrapt. Answers how it went, never
/// the login. Local pages only.
#[tauri::command]
pub async fn connect_ai_tool(
    webview: Webview,
    shell: Shell<'_>,
    id: String,
) -> Result<ConnectResult, String> {
    require_shell(&webview)?;
    Ok(shell.connect_ai_tool(&id).await)
}

/// "Cancel" on the AI page: stops the running sign-in. Local pages only.
#[tauri::command]
pub fn cancel_ai_connect(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.cancel_ai_connect();
    Ok(())
}

/// "Continue" on the AI page: keeps the chosen plugins with the logins, sets up and starts the
/// local Wrapt, and loads its setup page hidden when it is ready. Local pages only.
#[tauri::command]
pub async fn begin_local_setup(
    webview: Webview,
    shell: Shell<'_>,
    plugins: Vec<String>,
    keys: Vec<PastedKey>,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .begin_local_setup(plugins, keys)
        .await
        .map_err(|e| e.to_string())
}

/// The "Setting up" page's buttons on a failed step: `retry` or `skip` (refused for a step the
/// setup needs). Local pages only.
#[tauri::command]
pub fn decide_local_setup(
    webview: Webview,
    shell: Shell<'_>,
    decision: Decision,
) -> Result<(), String> {
    require_shell(&webview)?;
    shell
        .decide_local_setup(decision)
        .map_err(|e| e.to_string())
}

/// The local setup page takes the answers: once, and `null` for any other caller. The local
/// Wrapt's webview only.
#[tauri::command]
pub fn take_local_setup(webview: Webview, shell: Shell<'_>) -> Result<Option<TakenSetup>, String> {
    let Ok(id) = require_local_webview(&webview, &shell) else {
        return Ok(None);
    };
    Ok(shell.take_local_setup(&id))
}

/// The local setup page reports one step to the "Setting up" page. The local Wrapt's webview
/// only.
#[tauri::command]
pub fn local_setup_step(
    webview: Webview,
    shell: Shell<'_>,
    step: String,
    state: String,
    reason: Option<String>,
) -> Result<(), String> {
    let id = require_local_webview(&webview, &shell)?;
    shell
        .local_setup_step(&id, &step, &state, reason.as_deref())
        .map_err(|e| e.to_string())
}

/// The local setup page asks what the person decided about a failed step: `retry`, `skip` or
/// `none`, each decision once. The local Wrapt's webview only.
#[tauri::command]
pub fn local_setup_decision(webview: Webview, shell: Shell<'_>) -> Result<&'static str, String> {
    let id = require_local_webview(&webview, &shell)?;
    shell.local_setup_decision(&id).map_err(|e| e.to_string())
}

/// Continue under the finished list: the new Wrapt comes to the front. Local pages only.
#[tauri::command]
pub async fn open_local_setup(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    require_shell(&webview)?;
    shell.open_local_setup().await.map_err(|e| e.to_string())
}

/// The local setup page applied everything: it goes on to `/setup`, hidden, and the list in front
/// offers Continue. The local Wrapt's webview only.
#[tauri::command]
pub async fn local_setup_done(webview: Webview, shell: Shell<'_>) -> Result<(), String> {
    let id = require_local_webview(&webview, &shell)?;
    shell
        .local_setup_done(&id)
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}
