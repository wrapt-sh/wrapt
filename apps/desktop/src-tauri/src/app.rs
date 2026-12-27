//! The app: plugins, state, setup and the deep-link and tray dispatch.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tauri::{Manager as _, RunEvent};

use crate::ai_tools::{self, AiTools};
use crate::api::HttpApi;
use crate::backoff::OsRandom;
use crate::click::{self, TAG_KEY};
use crate::commands;
use crate::deeplink;
use crate::feed::WsConnector;
use crate::instances::InstanceStore;
use crate::localserver::{self, Server, TokioSpawner};
use crate::notified::NotifiedStore;
use crate::notify::BadgeTotal;
use crate::pages::Page;
use crate::quit::{Ending, Quit, QuitHost};
use crate::runnermode::{self, Runner};
use crate::runnersys::SystemCommands;
use crate::shell::{Host as _, Redemption, Shell};
use crate::start::Platform;
use crate::supervisor::Supervisor;
use crate::tokens::{DesktopTokenStore, KeyringTokenStore};
use crate::tray;
use crate::watcher::{Deps, ReqwestInboxFactory, SystemClock};
use crate::windows::{AppBadge, TauriHost, TauriNotifier};

/// The shell as the app runs it.
pub type AppShell = Shell<HttpApi, DesktopTokenStore, TauriHost>;

type AppSupervisor = Supervisor<
    WsConnector,
    ReqwestInboxFactory,
    DesktopTokenStore,
    Arc<TauriNotifier>,
    BadgeTotal<Arc<AppBadge>>,
    SystemClock,
    OsRandom,
>;

/// How long after handing a ticket to a window the shell checks that the window navigated.
const REDEMPTION_CHECK: Duration = Duration::from_secs(8);

// The desktop shell is outside the server's Ctx/Clock design (ADR-0001); this is its one wall-clock
// read, injected into the shell as a closure so tests control time.
#[allow(clippy::disallowed_methods)]
fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Handles a raw `wrapt://` (or legacy `workplace://`) argument of a second launch (the strict parser sees the text),
/// then checks the redemption it may have started.
pub fn dispatch_link(shell: &Arc<AppShell>, raw: String) {
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        if let Some(redemption) = shell.handle_deep_link(&raw).await {
            schedule_check(&shell, redemption);
        }
    });
}

/// Handles a link the deep-link plugin delivered already parsed (cold start or open-url event):
/// the canonical form, see `deeplink::parse_delivered`.
pub fn dispatch_delivered(shell: &Arc<AppShell>, url: tauri::Url) {
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        if let Some(redemption) = shell.handle_delivered_link(&url).await {
            schedule_check(&shell, redemption);
        }
    });
}

fn schedule_check(shell: &Arc<AppShell>, redemption: Redemption) {
    let shell = Arc::clone(shell);
    // A plain thread for the wait; the check itself runs on the async runtime.
    std::thread::spawn(move || {
        std::thread::sleep(REDEMPTION_CHECK);
        tauri::async_runtime::spawn(async move { shell.check_redemption(&redemption) });
    });
}

/// A tap on a notification: the instance's window opens on the item (or the Inbox). The tap is the
/// only trigger; ordinary focus or activation never navigates.
pub fn dispatch_click(shell: &Arc<AppShell>, notifier: &Arc<TauriNotifier>, tag: &str) {
    let Some(pending) = notifier.take_click(tag) else {
        return;
    };
    let Some(deeplink::Resolution::Navigate { instance_id, url }) =
        click::route(&shell.instances(), &pending, now_secs())
    else {
        return;
    };
    let mut rest = url.path().to_owned();
    if let Some(query) = url.query() {
        rest.push('?');
        rest.push_str(query);
    }
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        let _ = shell.open_instance(&instance_id, Some(&rest)).await;
    });
}

/// The first screen, at app start and when the window is reopened: the Wrapt used last opens
/// unless a link asked for something else (OS3h-2, D5).
pub fn dispatch_launch(shell: &Arc<AppShell>, has_link: bool) {
    if let Some(id) = shell.launch(has_link) {
        let shell = Arc::clone(shell);
        tauri::async_runtime::spawn(async move {
            let _ = shell.open_instance(&id, None).await;
        });
    }
}

/// A Dock click, a second launch or the tray's "Open Wrapt": the window comes to the front, or
/// is made again as at app start when it was closed.
pub fn dispatch_reopen(shell: &Arc<AppShell>) {
    if shell.host().has_window() {
        shell.host().focus_window();
    } else {
        dispatch_launch(shell, false);
    }
}

/// The tray's "Open".
pub fn dispatch_open(shell: &Arc<AppShell>, id: String) {
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        let _ = shell.open_instance(&id, None).await;
    });
}

/// The tray's "Sign in".
pub fn dispatch_sign_in(shell: &Arc<AppShell>, id: String) {
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        let _ = shell.start_sign_in(&id).await;
    });
}

/// The tray's "Sign out": a failure is shown in the picker.
pub fn dispatch_sign_out(shell: &Arc<AppShell>, id: String) {
    let shell = Arc::clone(shell);
    tauri::async_runtime::spawn(async move {
        if shell.sign_out(&id).await.is_err() {
            shell
                .host()
                .show_page(&Page::Notice(crate::pages::Notice::SignOutFailed));
        }
    });
}

/// Starts the app.
pub fn run() {
    let built = tauri::Builder::default()
        // First, so a second launch hands its arguments over before anything else starts.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            let Some(shell) = app.try_state::<Arc<AppShell>>().map(|s| Arc::clone(&s)) else {
                return;
            };
            let mut linked = false;
            for arg in args.into_iter().filter(|a| crate::deeplink::is_link(a)) {
                linked = true;
                dispatch_link(&shell, arg);
            }
            if !linked {
                dispatch_reopen(&shell);
            }
        }))
        // The opener plugin is deliberately not registered: its click interception would open
        // pages' links on its own. The shell calls the opener crate's Rust function instead,
        // after `external::validate`.
        .plugin(tauri_plugin_deep_link::init())
        // Rust-only: no capability gives it to a page.
        .plugin(tauri_plugin_notification::init())
        .invoke_handler(tauri::generate_handler![
            commands::list_instances,
            commands::remove_instance,
            commands::open_instance,
            commands::start_sign_in,
            commands::app_version,
            commands::open_external,
            commands::set_badge,
            commands::desktop_info,
            commands::sign_out,
            commands::local_server_state,
            commands::start_local_server,
            commands::retry_local_server,
            commands::remove_local_server,
            commands::local_server_open,
            commands::start_options,
            commands::join_instance,
            commands::repoint_instance,
            commands::moved_instance,
            commands::runner_state,
            commands::runner_prepare,
            commands::runner_stop,
            commands::runner_remove,
            commands::runner_open_lima,
            commands::show_switcher,
            commands::show_current,
            commands::local_setup_options,
            commands::connect_ai_tool,
            commands::cancel_ai_connect,
            commands::begin_local_setup,
            commands::decide_local_setup,
            commands::open_local_setup,
            commands::open_setup_link,
            commands::take_local_setup,
            commands::local_setup_step,
            commands::local_setup_decision,
            commands::local_setup_done,
        ])
        .setup(|app| {
            let handle = app.handle().clone();
            let data_dir = handle.path().app_data_dir()?;
            // Before anything reads the directory: the Workplace-era one moves to this identifier's
            // (ADR-0124). A failure leaves the old data in place for the next start.
            if let Err(e) = crate::datadir::migrate_beside(&data_dir) {
                eprintln!("wrapt-desktop: could not move the old data directory: {e}");
            }
            // A sign-in of an AI tool cut short by a crash may have left a login in its private
            // directory: it goes before anything else runs.
            if let Err(e) = ai_tools::clean_tmp(&data_dir) {
                eprintln!("wrapt-desktop: could not clear the setup's temporary folder: {e}");
            }
            let store = InstanceStore::open(data_dir.join("instances.json"))?;
            let server_home = localserver::home_of(&data_dir);
            let version = handle.package_info().version.to_string();
            let api = HttpApi::new(&format!("Wrapt-Desktop/{version}"))?;
            let shell = Arc::new(Shell::new(
                api,
                KeyringTokenStore::desktop(),
                TauriHost::new(handle.clone(), data_dir.clone()),
                store,
                data_dir,
                &version,
                Box::new(now_secs),
            ));
            app.manage(Arc::clone(&shell));
            // The local server (OV3): the supervisor of the bundled `wrapt`, attached before
            // anything can open an instance. `WRAPT_DESKTOP_SERVER_DIR` points a development
            // build at a source build's directory. It runs whenever its record exists.
            let server_dir = localserver::bin_dir(
                handle.path().resource_dir().ok().as_deref(),
                std::env::var_os("WRAPT_DESKTOP_SERVER_DIR").as_deref(),
            );
            if let Some(dir) = server_dir {
                let spec = localserver::command_line(&dir, &server_home);
                shell.attach_local_server(Arc::new(Server::new(TokioSpawner, spec)));
                let launched = Arc::clone(&shell);
                tauri::async_runtime::spawn(async move { launched.start_local_at_launch() });
            }

            // The runner mode (OV3, D5): a Mac or a Linux computer only. The thread image comes
            // from the build (`WRAPT_DESKTOP_THREAD_IMAGE`); without one the card says "Not
            // available in this build".
            if Platform::current() != Platform::Windows {
                let config = runnermode::Config {
                    platform: Platform::current(),
                    arch: std::env::consts::ARCH.to_owned(),
                    thread_image: runnermode::stamped_image(runnermode::STAMPED_IMAGE),
                    resources: runnermode::runner_dir(handle.path().resource_dir().ok().as_deref()),
                };
                let commands = SystemCommands::new(&handle.path().app_data_dir()?);
                shell.attach_runner(Arc::new(Runner::new(commands, config)));
                // The AI tools the local setup finds and connects (a Wrapt on this computer
                // exists on a Mac and on Linux only).
                let tools = AiTools::new(ai_tools::Config::system(&handle.path().app_data_dir()?));
                shell.attach_ai_tools(Arc::new(tools));
            }

            use tauri_plugin_deep_link::DeepLinkExt as _;
            #[cfg(all(debug_assertions, any(windows, target_os = "linux")))]
            let _ = app.deep_link().register_all();
            let for_links = Arc::clone(&shell);
            app.deep_link().on_open_url(move |event| {
                for url in event.urls() {
                    dispatch_delivered(&for_links, url);
                }
            });

            tray::install(&handle, &shell.list_instances())?;

            // Notifications: one watcher per signed-in instance, the aggregate unread count in
            // the dock badge and the tray tooltip, and a tap routed to the instance's window.
            let notifier = Arc::new(TauriNotifier::new(handle.clone()));
            let tapped_shell = Arc::clone(&shell);
            let tapped_notifier = Arc::clone(&notifier);
            {
                use tauri_plugin_notification::NotificationExt as _;
                let _ = handle.notification().on_action(move |performed| {
                    let extra = performed.notification().map(|n| n.extra());
                    let tag = click::tapped_tag(
                        performed.action_id(),
                        extra.and_then(|e| e.get(TAG_KEY)),
                    );
                    if let Some(tag) = tag {
                        dispatch_click(&tapped_shell, &tapped_notifier, &tag);
                    }
                });
            }
            let supervisor: Arc<AppSupervisor> = Supervisor::new(Arc::new(Deps {
                connector: WsConnector,
                inboxes: ReqwestInboxFactory,
                tokens: KeyringTokenStore::desktop(),
                notifier,
                badges: BadgeTotal::new(shell.host().badge()),
                clock: SystemClock,
                store: NotifiedStore::new(handle.path().app_data_dir()?.join("notified")),
                client: format!("wrapt-desktop/{version}"),
            }));
            let for_changes = Arc::clone(&supervisor);
            shell.set_observer(Box::new(move |instances| for_changes.sync(instances)));
            let first = shell.instances();
            tauri::async_runtime::spawn(async move { supervisor.sync(&first) });
            // The first screen. A launch link (a cold start by `wrapt://` or the legacy
            // `workplace://`) takes precedence over opening the Wrapt used last; then the version
            // guard.
            let links = app
                .deep_link()
                .get_current()
                .ok()
                .flatten()
                .unwrap_or_default();
            dispatch_launch(&shell, !links.is_empty());
            for url in links {
                dispatch_delivered(&shell, url);
            }
            let guard = Arc::clone(&shell);
            tauri::async_runtime::spawn(async move { guard.startup_check().await });
            Ok(())
        })
        .build(tauri::generate_context!());

    match built {
        // The tray keeps the app alive when the last window closes; every quit stops the local
        // server first (`quit.rs`).
        Ok(app) => {
            let quit = Quit::default();
            app.run(move |handle, event| {
                // A Dock click with no window open makes it again (macOS).
                #[cfg(target_os = "macos")]
                if let RunEvent::Reopen { .. } = event {
                    if let Some(shell) = handle.try_state::<Arc<AppShell>>() {
                        dispatch_reopen(&shell);
                    }
                    return;
                }
                match event {
                    RunEvent::ExitRequested { api, code, .. } => {
                        let ending = code.map_or(Ending::WindowsClosed, Ending::ExitAsked);
                        quit.on_ending(
                            ending,
                            &AppQuit {
                                handle,
                                api: Some(&api),
                            },
                        );
                    }
                    RunEvent::Exit => {
                        quit.on_ending(Ending::Exit, &AppQuit { handle, api: None });
                    }
                    _ => {}
                }
            });
        }
        Err(e) => eprintln!("wrapt-desktop failed to start: {e}"),
    }
}

/// The app's side of a quit (`quit.rs`).
struct AppQuit<'a> {
    handle: &'a tauri::AppHandle,
    api: Option<&'a tauri::ExitRequestApi>,
}

impl AppQuit<'_> {
    fn shell(&self) -> Option<Arc<AppShell>> {
        self.handle
            .try_state::<Arc<AppShell>>()
            .map(|s| Arc::clone(&s))
    }
}

impl QuitHost for AppQuit<'_> {
    fn keep_running(&self) {
        if let Some(api) = self.api {
            api.prevent_exit();
        }
    }

    fn stop_server_then_exit(&self, code: i32) {
        let handle = self.handle.clone();
        let shell = self.shell();
        tauri::async_runtime::spawn(async move {
            if let Some(shell) = shell {
                shell.stop_local_server().await;
            }
            handle.exit(code);
        });
    }

    // On the main thread, which is what macOS waits for before it ends the process. The stop
    // itself runs on the async runtime's own threads.
    fn stop_server_and_wait(&self) {
        if let Some(shell) = self.shell() {
            tauri::async_runtime::block_on(async move { shell.stop_local_server().await });
        }
    }
}
