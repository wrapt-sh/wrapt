//! The one app window (OS3h-2): the shell's local webview and one isolated child webview per
//! opened instance, exactly one of them in front. This is the thin Tauri side of
//! [`crate::shell::Host`]; what is in front is decided by [`crate::screen`], every other decision
//! comes from [`crate::nav`] and [`crate::shell`].

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tauri::webview::{NewWindowResponse, PageLoadEvent, WebviewBuilder};
use tauri::window::WindowBuilder;
use tauri::{AppHandle, LogicalPosition, Manager as _, Url, WebviewUrl, Window, WindowEvent, Wry};

use crate::app::AppShell;
use crate::capabilities::{SHELL_LABEL, WINDOW_LABEL, instance_capability};
use crate::click::{ClickRegistry, PendingClick, TAG_KEY};
use crate::instances::Instance;
use crate::nav::{Navigation, decide_navigation, new_window_target, window_label};
use crate::notify::{BadgeSink, Latest, Notifier};
use crate::notifytext::Text;
use crate::pages::Page;
use crate::screen::{Front, Screen};
use crate::shell::{Host, HostError, InstanceView, Show};

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The size the window returns to when the person restores it from filling the screen.
const RESTORE_SIZE: (f64, f64) = (1280.0, 800.0);
const MIN_SIZE: (f64, f64) = (640.0, 480.0);

/// The real [`Host`].
pub struct TauriHost {
    app: AppHandle<Wry>,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    data_dir: PathBuf,
    loads: Arc<Mutex<HashMap<String, u64>>>,
    capabilities: Mutex<HashSet<String>>,
    badge: Arc<AppBadge>,
    /// What the window shows; reset when the window closes.
    screen: Arc<Mutex<Screen>>,
    /// Held across every change of the front: the request's `still_wanted` is asked and the
    /// change applied under it, so a later request that finished first is never undone, and two
    /// changes never interleave their show and hide calls. Only non-blocking calls are made under
    /// it (webview creation and size reads wait for the main thread and happen before it).
    transition: Mutex<()>,
    /// The name of each loaded instance, for the window title.
    names: Mutex<HashMap<String, String>>,
}

impl TauriHost {
    #[must_use]
    pub fn new(app: AppHandle<Wry>, data_dir: PathBuf) -> Self {
        let app_for_badge = app.clone();
        Self {
            app,
            data_dir,
            loads: Arc::new(Mutex::new(HashMap::new())),
            capabilities: Mutex::new(HashSet::new()),
            badge: Arc::new(AppBadge::new(app_for_badge)),
            screen: Arc::new(Mutex::new(Screen::default())),
            transition: Mutex::new(()),
            names: Mutex::new(HashMap::new()),
        }
    }

    /// The app-level badge sink (shared with the supervisor).
    #[must_use]
    pub fn badge(&self) -> Arc<AppBadge> {
        Arc::clone(&self.badge)
    }

    /// Whether the app window exists (a Dock click or a second launch otherwise reopens it).
    #[must_use]
    pub fn has_window(&self) -> bool {
        self.app.get_window(WINDOW_LABEL).is_some()
    }

    /// Brings the existing app window to the front.
    pub fn focus_window(&self) {
        if let Some(window) = self.app.get_window(WINDOW_LABEL) {
            let _ = window.unminimize();
            let _ = window.show();
            let _ = window.set_focus();
        }
    }

    fn shell(app: &AppHandle<Wry>) -> Option<Arc<AppShell>> {
        app.try_state::<Arc<AppShell>>().map(|s| Arc::clone(&s))
    }

    /// The app window, made when there is none: it opens filling the screen (maximized, not
    /// macOS full screen) and holds no webview of its own.
    fn window(&self) -> Result<Window<Wry>, HostError> {
        if let Some(window) = self.app.get_window(WINDOW_LABEL) {
            return Ok(window);
        }
        let built = WindowBuilder::new(&self.app, WINDOW_LABEL)
            .title("Wrapt")
            .maximized(true)
            .inner_size(RESTORE_SIZE.0, RESTORE_SIZE.1)
            .min_inner_size(MIN_SIZE.0, MIN_SIZE.1)
            .build();
        let window = match built {
            Ok(window) => window,
            // Another request made it at the same moment: use that one.
            Err(_) => return self.app.get_window(WINDOW_LABEL).ok_or(HostError),
        };
        lock(&self.screen).window_closed();
        let screen = Arc::clone(&self.screen);
        let app = self.app.clone();
        window.on_window_event(move |event| {
            // Closing the window closes every webview in it; the app keeps running in the tray,
            // and whatever was still on its way to the window shows nothing (it stays closed).
            if matches!(event, WindowEvent::Destroyed) {
                lock(&screen).window_closed();
                if let Some(shell) = Self::shell(&app) {
                    shell.window_closed();
                }
            }
        });
        // A window now exists: the badge the app was holding can be shown.
        self.badge.reapply();
        Ok(window)
    }

    /// The window's inner size in logical units: a new child webview fills it, and
    /// `auto_resize` keeps it filling it.
    fn fill(window: &Window<Wry>) -> tauri::LogicalSize<f64> {
        let scale = window.scale_factor().unwrap_or(1.0);
        window.inner_size().map_or_else(
            |_| tauri::LogicalSize::new(RESTORE_SIZE.0, RESTORE_SIZE.1),
            |size| size.to_logical(scale),
        )
    }

    /// Shows the webview in front (by [`Screen`]) and hides the others, then sets the title.
    fn apply_front(&self, window: &Window<Wry>) {
        let front = lock(&self.screen).front().cloned();
        let (visible, title) = match &front {
            Some(Front::Wrapt(id)) => {
                let name = lock(&self.names).get(id).cloned().unwrap_or_default();
                (window_label(id), format!("Wrapt - {name}"))
            }
            Some(Front::Page) | None => (SHELL_LABEL.to_owned(), "Wrapt".to_owned()),
        };
        let webviews = window.webviews();
        // The new one first, so the window is never empty between the two.
        if let Some(shown) = webviews.iter().find(|w| w.label() == visible) {
            let _ = shown.show();
            let _ = shown.set_focus();
        }
        for webview in webviews.iter().filter(|w| w.label() != visible) {
            let _ = webview.hide();
        }
        let _ = window.set_title(&title);
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }

    fn build_instance_webview(
        &self,
        window: &Window<Wry>,
        instance: &Instance,
        url: &Url,
    ) -> Result<(), HostError> {
        let label = window_label(&instance.id);
        // The capability comes first: the page may call a command as soon as it loads. It is added
        // once per label; it names this origin and this webview only (and the setup page's
        // commands only for the Wrapt on this computer).
        if !lock(&self.capabilities).contains(&label) {
            self.app
                .add_capability(instance_capability(
                    &label,
                    &instance.origin,
                    instance.local,
                ))
                .map_err(|_| HostError)?;
            lock(&self.capabilities).insert(label.clone());
        }

        let nav_app = self.app.clone();
        let nav_origin = instance.origin.clone();
        let nav_id = instance.id.clone();
        let window_app = self.app.clone();
        let loads = Arc::clone(&self.loads);
        let load_label = label.clone();

        let builder = WebviewBuilder::new(&label, WebviewUrl::External(url.clone()))
            // Fills the window and follows its size.
            .auto_resize()
            // dragDropEnabled: false
            .disable_drag_drop_handler()
            .on_navigation(move |target| {
                // The shell decides first: the one allowance a local sign-in page was given
                // loads once (OV3), anything else follows the origin rule.
                let shell = Self::shell(&nav_app);
                let decision = shell.as_ref().map_or_else(
                    || decide_navigation(&nav_origin, target),
                    |shell| shell.decide_navigation(&nav_id, target),
                );
                match decision {
                    Navigation::Allow => true,
                    Navigation::Login {
                        purpose,
                        destination,
                    } => {
                        if let Some(shell) = shell {
                            let id = nav_id.clone();
                            if shell.is_local_instance(&id) {
                                // The local Wrapt: `/auth/options` decides, which takes a
                                // request; the navigation itself is cancelled below.
                                let url = target.clone();
                                tauri::async_runtime::spawn(async move {
                                    let _ = shell
                                        .on_local_login_navigation(
                                            &id,
                                            &url,
                                            purpose,
                                            destination.as_deref(),
                                        )
                                        .await;
                                });
                            } else {
                                let _ =
                                    shell.on_login_navigation(&id, purpose, destination.as_deref());
                            }
                        }
                        false
                    }
                    Navigation::External(external) => {
                        if let Some(shell) = shell {
                            let _ = shell.open_external(external.as_str());
                        }
                        false
                    }
                    Navigation::Block => false,
                }
            })
            .on_new_window(move |target, _features| {
                // Never a second webview: only the system browser, and only a URL the rule accepts.
                if let (Some(valid), Some(shell)) =
                    (new_window_target(&target), Self::shell(&window_app))
                {
                    let _ = shell.open_external(valid.as_str());
                }
                NewWindowResponse::Deny
            })
            .on_page_load(move |_webview, payload| {
                if matches!(payload.event(), PageLoadEvent::Started) {
                    *lock(&loads).entry(load_label.clone()).or_default() += 1;
                }
            });

        // Isolation: one web data store per instance.
        #[cfg(target_os = "macos")]
        let builder = match crate::nav::data_store_identifier(&instance.id) {
            // macOS 14 and later; older systems ignore it and share one store (ADR-0116).
            Some(bytes) => builder.profile_identifier(bytes),
            None => return Err(HostError),
        };
        #[cfg(not(target_os = "macos"))]
        let builder =
            builder.data_directory(crate::instances::store_dir(&self.data_dir, &instance.id));

        window
            .add_child(builder, LogicalPosition::new(0.0, 0.0), Self::fill(window))
            .map(|_| ())
            .map_err(|_| HostError)
    }
}

impl Host for TauriHost {
    fn show_instance(
        &self,
        instance: &Instance,
        url: &Url,
        show: Show<'_>,
    ) -> Result<bool, HostError> {
        let label = window_label(&instance.id);
        let Show::Front {
            navigate,
            still_wanted,
        } = show
        else {
            // In place: the webview loads where it is, and the front does not change.
            if let Some(webview) = self.app.get_webview(&label) {
                webview.navigate(url.clone()).map_err(|_| HostError)?;
            }
            return Ok(false);
        };
        // Nothing is made for a request that was already overtaken (or whose window was closed).
        if !still_wanted() {
            return Ok(false);
        }
        let window = self.window()?;
        lock(&self.names).insert(instance.id.clone(), instance.name.clone());
        let made = self.app.get_webview(&label).is_none()
            && match self.build_instance_webview(&window, instance, url) {
                Ok(()) => true,
                // Made by another request at the same moment: it exists now.
                Err(e) => self.app.get_webview(&label).map(|_| false).ok_or(e)?,
            };
        let _transition = lock(&self.transition);
        if !still_wanted() {
            // A later request has the window: the webview made for this one goes again.
            if made && let Some(webview) = self.app.get_webview(&label) {
                let _ = webview.close();
            }
            self.apply_front(&window);
            return Ok(false);
        }
        if navigate && !made {
            // A link or a destination: loaded even in an existing webview, `/` included.
            if let Some(webview) = self.app.get_webview(&label) {
                webview.navigate(url.clone()).map_err(|_| HostError)?;
            }
        }
        lock(&self.screen).show_wrapt(&instance.id);
        self.apply_front(&window);
        Ok(true)
    }

    fn load_instance_hidden(
        &self,
        instance: &Instance,
        url: &Url,
        still_wanted: &dyn Fn() -> bool,
    ) -> Result<bool, HostError> {
        let label = window_label(&instance.id);
        // Nothing is made for a request that was already overtaken, and no window is made for
        // one: a closed window stays closed.
        if !still_wanted() {
            return Ok(false);
        }
        let Some(window) = self.app.get_window(WINDOW_LABEL) else {
            return Ok(false);
        };
        lock(&self.names).insert(instance.id.clone(), instance.name.clone());
        let made = self.app.get_webview(&label).is_none()
            && match self.build_instance_webview(&window, instance, url) {
                Ok(()) => true,
                // Made by another request at the same moment: it exists now.
                Err(e) => self.app.get_webview(&label).map(|_| false).ok_or(e)?,
            };
        let webview = self.app.get_webview(&label).ok_or(HostError)?;
        if made {
            // A new webview is made on top of the others: it goes behind at once.
            let _ = webview.hide();
        }
        let _transition = lock(&self.transition);
        if !still_wanted() {
            // A later request has the window: the webview made for this one goes again.
            if made {
                let _ = webview.close();
            }
            return Ok(false);
        }
        if !made {
            // Loaded where it is: shown only if it was already in front.
            webview.navigate(url.clone()).map_err(|_| HostError)?;
        }
        Ok(true)
    }

    fn close_instance(&self, instance_id: &str) {
        if let Some(webview) = self.app.get_webview(&window_label(instance_id)) {
            let _ = webview.close();
        }
        lock(&self.names).remove(instance_id);
        let was_front = {
            let _transition = lock(&self.transition);
            lock(&self.screen).close_wrapt(instance_id)
        };
        // It was in front: the list takes its place.
        if was_front {
            self.show_page(&Page::Picker);
        }
    }

    fn show_page_if(&self, page: &Page, still_wanted: &dyn Fn() -> bool) -> bool {
        if !still_wanted() {
            return false;
        }
        let relative = page.relative_url();
        let Ok(window) = self.window() else {
            eprintln!("wrapt-desktop: the app window could not be made");
            return false;
        };
        let made = self.app.get_webview(SHELL_LABEL).is_none() && {
            let builder =
                WebviewBuilder::new(SHELL_LABEL, WebviewUrl::App(relative.clone().into()))
                    .auto_resize()
                    .disable_drag_drop_handler()
                    // Local pages only; nothing here navigates away.
                    .on_navigation(|target| {
                        matches!(target.scheme(), "tauri" | "about")
                            || target.host_str() == Some("tauri.localhost")
                    });
            // Made by another request at the same moment when it fails: it exists now.
            window
                .add_child(builder, LogicalPosition::new(0.0, 0.0), Self::fill(&window))
                .is_ok()
        };
        let _transition = lock(&self.transition);
        if !still_wanted() {
            // A later request has the window; a webview made just now goes behind again.
            self.apply_front(&window);
            return false;
        }
        if !made {
            let Some(webview) = self.app.get_webview(SHELL_LABEL) else {
                return false;
            };
            // From the root: the page that is open may stand in a folder (the setup bundle).
            let literal = serde_json::to_string(&format!("/{relative}")).unwrap_or_default();
            if webview
                .eval(format!("location.replace({literal})"))
                .is_err()
            {
                eprintln!("wrapt-desktop: the page could not be shown");
                return false;
            }
        }
        lock(&self.screen).show_page();
        self.apply_front(&window);
        true
    }

    fn current_wrapt(&self) -> Option<String> {
        lock(&self.screen).return_target().map(str::to_owned)
    }

    fn show_current(&self, still_wanted: &dyn Fn() -> bool) -> bool {
        let _transition = lock(&self.transition);
        if !still_wanted() {
            return false;
        }
        let Some(id) = self.current_wrapt() else {
            return false;
        };
        let Some(window) = self.app.get_window(WINDOW_LABEL) else {
            return false;
        };
        if self.app.get_webview(&window_label(&id)).is_none() {
            lock(&self.screen).close_wrapt(&id);
            return false;
        }
        lock(&self.screen).show_wrapt(&id);
        self.apply_front(&window);
        true
    }

    fn eval(&self, label: &str, script: String) -> Result<(), HostError> {
        let webview = self.app.get_webview(label).ok_or(HostError)?;
        webview.eval(script).map_err(|_| HostError)
    }

    fn load_count(&self, label: &str) -> u64 {
        lock(&self.loads).get(label).copied().unwrap_or(0)
    }

    fn open_external(&self, url: &Url) -> Result<(), HostError> {
        // The Rust API of the opener crate, not the plugin: no init script, no click interception.
        tauri_plugin_opener::open_url(url.as_str(), None::<&str>).map_err(|_| HostError)
    }

    fn open_folder(&self, path: &Path) -> Result<(), HostError> {
        // The same Rust function as for URLs, on a path the shell chose (never one from a page).
        tauri_plugin_opener::open_path(path, None::<&str>).map_err(|_| HostError)
    }

    fn instances_changed(&self, instances: &[Instance]) {
        // The tray offers "Sign out" only for an instance with a token, so it needs the shell's
        // view of the list (a keychain read per instance).
        let views = Self::shell(&self.app).map_or_else(
            || {
                instances
                    .iter()
                    .map(|i| InstanceView {
                        id: i.id.clone(),
                        name: i.name.clone(),
                        origin: i.origin.as_str().to_owned(),
                        last_used: i.last_used,
                        signed_in: false,
                        local: i.local,
                        current: false,
                    })
                    .collect()
            },
            |shell| shell.list_instances(),
        );
        crate::tray::refresh(&self.app, &views);
    }

    #[cfg(target_os = "macos")]
    async fn clear_web_data(&self, instance_id: &str) -> Result<(), HostError> {
        // macOS 14 and later: the webview's `WKWebsiteDataStore` is identified by the instance id,
        // and removing it works while no webview uses it. The webview was just closed, which
        // finishes on the main thread, so a store still "in use" gets a few short retries.
        // Earlier macOS versions share one store that cannot be cleared (ADR-0116).
        if !macos_has_custom_data_stores() {
            return Ok(());
        }
        let bytes = crate::nav::data_store_identifier(instance_id).ok_or(HostError)?;
        for attempt in 0..5 {
            if attempt > 0 {
                let _ = tauri::async_runtime::spawn_blocking(|| {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                })
                .await;
            }
            if self.app.remove_profile(bytes).await.is_ok() {
                return Ok(());
            }
        }
        Err(HostError)
    }

    #[cfg(not(target_os = "macos"))]
    async fn clear_web_data(&self, _instance_id: &str) -> Result<(), HostError> {
        // Windows and Linux keep the instance's data in `stores/<id>`, which the shell deletes.
        Ok(())
    }
}

/// Whether this macOS has per-identifier data stores (macOS 14 and later); older ones ignore the
/// identifier and the removal API does not exist there.
#[cfg(target_os = "macos")]
fn macos_has_custom_data_stores() -> bool {
    std::process::Command::new("sw_vers")
        .arg("-productVersion")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|v| {
            v.trim()
                .split('.')
                .next()
                .and_then(|m| m.parse::<u32>().ok())
        })
        .is_some_and(|major| major >= 14)
}

/// The app-level badge: applies the aggregate unread count to the app window, remembers it,
/// re-applies it when the window is created, and
/// mirrors it in the tray tooltip. The platform calls are no-ops where unsupported (Windows has no
/// badge count, Linux no tray tooltip) and never an error.
pub struct AppBadge {
    latest: Latest<Box<dyn Fn(Option<i64>) + Send + Sync>>,
}

impl AppBadge {
    #[must_use]
    pub fn new(app: AppHandle<Wry>) -> Self {
        Self {
            latest: Latest::new(Box::new(move |value| apply_badge(&app, value))),
        }
    }

    /// Applies the remembered value again (a window appeared).
    pub fn reapply(&self) {
        self.latest.reapply();
    }
}

fn apply_badge(app: &AppHandle<Wry>, value: Option<i64>) {
    // The one app window carries it; with no window it waits for `reapply`.
    if let Some(window) = app.get_window(WINDOW_LABEL) {
        let _ = window.set_badge_count(value);
    }
    crate::tray::set_unread(app, u32::try_from(value.unwrap_or(0)).unwrap_or(0));
}

impl BadgeSink for AppBadge {
    fn set(&self, value: Option<i64>) {
        self.latest.set(value);
    }
}

/// Raises the OS notifications through `tauri-plugin-notification` and keeps what a tap opens.
pub struct TauriNotifier {
    app: AppHandle<Wry>,
    clicks: Mutex<ClickRegistry>,
}

impl TauriNotifier {
    #[must_use]
    pub fn new(app: AppHandle<Wry>) -> Self {
        Self {
            app,
            clicks: Mutex::new(ClickRegistry::default()),
        }
    }

    /// What the tapped notification of `tag` opens, once.
    pub fn take_click(&self, tag: &str) -> Option<PendingClick> {
        lock(&self.clicks).take(tag)
    }
}

impl Notifier for TauriNotifier {
    fn notify(&self, _instance_id: &str, text: &Text, click: PendingClick) {
        use tauri_plugin_notification::NotificationExt as _;
        // One key per notification, so a second notification of the instance cannot take over the
        // destination of the first.
        let tag = lock(&self.clicks).register_next(click);
        // Not shown (no permission, no notification service): nothing to report to the person.
        let _ = self
            .app
            .notification()
            .builder()
            .title(&text.title)
            .body(&text.body)
            .extra(TAG_KEY, tag)
            .show();
    }

    fn forget_instance(&self, instance_id: &str) {
        lock(&self.clicks).forget_instance(instance_id);
    }
}
