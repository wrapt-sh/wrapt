//! Source guards for the Tauri glue, which cannot run without a GUI: the properties the plan
//! requires of it must not silently regress.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;

fn src(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(name)).unwrap()
}

/// The file without comment lines, so a comment cannot satisfy or trip a guard.
fn code(name: &str) -> String {
    src(name)
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_opener_plugin_is_not_registered_so_it_injects_no_click_interception() {
    for file in ["app.rs", "windows.rs", "commands.rs", "tray.rs"] {
        let text = code(file);
        assert!(!text.contains("tauri_plugin_opener::init"), "{file}");
        assert!(!text.contains("tauri_plugin_opener::Builder"), "{file}");
        if file != "windows.rs" {
            assert!(!text.contains("opener::"), "{file}");
        }
    }
    // The only use is the Rust function, in one place.
    assert!(code("windows.rs").contains("tauri_plugin_opener::open_url"));
    // The log folder opens through the same crate's Rust function, also in one place (a path
    // the shell chose, never one from a page).
    assert_eq!(
        code("windows.rs")
            .matches("tauri_plugin_opener::open_path")
            .count(),
        1
    );
}

#[test]
fn single_instance_comes_first_then_deep_link() {
    let text = code("app.rs");
    let single = text.find("tauri_plugin_single_instance::init").unwrap();
    let deep = text.find("tauri_plugin_deep_link::init").unwrap();
    assert!(single < deep);
}

#[test]
fn instance_webviews_are_isolated_guarded_and_never_spawn_webviews() {
    let text = code("windows.rs");
    assert!(text.contains("disable_drag_drop_handler"));
    assert!(text.contains("on_navigation"));
    assert!(text.contains("decide_navigation"));
    assert!(text.contains("on_new_window"));
    assert!(text.contains("NewWindowResponse::Deny"));
    assert!(!text.contains("NewWindowResponse::Allow"));
    assert!(!text.contains("NewWindowResponse::Create"));
    assert!(text.contains("data_store_identifier"));
    assert!(text.contains("data_directory"));
    // The capability is added before the webview is made.
    let at = text.find("fn build_instance_webview").unwrap();
    let body = &text[at..];
    let cap = body.find("add_capability").unwrap();
    let build = body.find(".add_child(builder").unwrap();
    assert!(cap < build);
    assert!(text.contains("instance_capability"));
}

/// The bodies of the functions in `text` (from `fn name(` to the next `\n    fn ` or the end).
fn fn_bodies(text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (at, _) in text.match_indices("    fn ") {
        let name_end = text[at + 7..].find('(').map_or(text.len(), |e| at + 7 + e);
        let name = text[at + 7..name_end].to_owned();
        let rest = &text[at + 7..];
        let end = rest.find("\n    fn ").map_or(text.len(), |e| at + 7 + e);
        out.push((name, text[at..end].to_owned()));
    }
    out
}

#[test]
fn every_change_of_the_front_asks_and_applies_under_the_transition_lock() {
    // A request's `still_wanted` is asked and the change made
    // under one lock, so a later request that finished first is never undone.
    let text = code("windows.rs");
    let mut changes = 0;
    for (name, body) in fn_bodies(&text) {
        if name == "apply_front" || !body.contains("self.apply_front(") {
            continue;
        }
        changes += 1;
        let lock = body
            .find("lock(&self.transition)")
            .unwrap_or_else(|| panic!("{name} changes the front without the transition lock"));
        assert!(lock < body.find("self.apply_front(").unwrap(), "{name}");
        if body.contains("still_wanted") {
            let asked = body.rfind("still_wanted()").unwrap();
            assert!(lock < asked, "{name}: the last ask comes under the lock");
        }
    }
    assert_eq!(changes, 3, "show_instance, show_page_if and show_current");
    // Nothing under it waits for the main thread: webviews are made before it is taken.
    for (name, body) in fn_bodies(&text) {
        if let Some(lock) = body.find("lock(&self.transition)") {
            let after = &body[lock..];
            for blocking in [
                "add_child",
                "build_instance_webview",
                "self.window()",
                "Self::fill(",
            ] {
                assert!(
                    !after.contains(blocking),
                    "{name}: {blocking} under the transition lock"
                );
            }
        }
    }
}

#[test]
fn closing_the_window_tells_the_shell_and_links_navigate_by_intent() {
    let text = code("windows.rs");
    // A closed window cancels what was on its way to it.
    let at = text.find("WindowEvent::Destroyed").unwrap();
    let arm = &text[at..at + text[at..].find("});").unwrap()];
    assert!(arm.contains("shell.window_closed()"), "{arm}");
    // Whether to load comes from the shell (`navigate`), never from the URL's path.
    assert!(!text.contains("url.path() != \"/\""));
    assert!(text.contains("if navigate && !made"));
    // The local sign-in loads in place and never takes the front.
    let signin = code("shell/localsignin.rs");
    assert!(signin.contains("Show::InPlace"));
    assert!(!signin.contains("Show::Front"));
}

#[test]
fn there_is_one_window_filling_the_screen_and_every_page_is_a_webview_in_it() {
    let text = code("windows.rs");
    // One window, made in one place, filling the screen (maximized, not macOS full screen).
    assert_eq!(text.matches("WindowBuilder::new(").count(), 1);
    assert!(!text.contains("WebviewWindowBuilder"));
    let at = text.find("WindowBuilder::new(").unwrap();
    let chain = &text[at..at + text[at..].find(".build()").unwrap()];
    assert!(chain.contains(".maximized(true)"), "{chain}");
    assert!(chain.contains("RESTORE_SIZE"), "{chain}");
    // Every webview is a child of it that follows its size: the shell's and each instance's.
    let webviews = text.matches("WebviewBuilder::new(").count();
    assert_eq!(webviews, 2, "the shell's webview and the instance webview");
    assert_eq!(text.matches(".add_child(builder").count(), webviews);
    assert_eq!(text.matches(".auto_resize()").count(), webviews);
    // Each instance keeps its own store inside the one window.
    assert!(text.contains(".profile_identifier(bytes)"));
    assert!(text.contains(".data_directory(crate::instances::store_dir"));
    // Commands see webviews, not windows.
    let commands = code("commands.rs");
    assert!(!commands.contains("WebviewWindow"));
    assert!(commands.contains("webview.label() == SHELL_LABEL"));
}

#[test]
fn every_external_open_goes_through_the_shell_rule() {
    for file in ["windows.rs", "commands.rs", "app.rs", "tray.rs"] {
        let text = code(file);
        let calls = text.matches(".open_external(").count();
        let through_shell = text.matches("shell.open_external(").count();
        assert_eq!(
            calls, through_shell,
            "{file}: a native open that skips external::validate"
        );
    }
}

#[test]
fn remote_commands_check_the_instance_webview_and_picker_commands_check_the_shell() {
    let text = code("commands.rs");
    assert!(text.contains("require_instance_webview"));
    assert!(text.contains("require_shell"));
    for command in [
        "open_external",
        "set_badge",
        "desktop_info",
        "show_switcher",
    ] {
        let at = text.find(&format!("pub fn {command}")).unwrap();
        let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
        assert!(body.contains("require_instance_webview"), "{command}");
    }
}

#[test]
fn the_notification_plugin_is_registered_and_no_page_facing_command_was_added() {
    let text = code("app.rs");
    assert!(text.contains("tauri_plugin_notification::init"));
    // The page-facing command list is the OS3h one plus OS3i-2's `sign_out`, the local server's
    // (OV3), the one window's two (OS3h-2) and the local setup's eleven (OV3b, OV6c): notifications are
    // Rust-only.
    let start = text.find("generate_handler![").unwrap();
    let list = &text[start..start + text[start..].find("])").unwrap()];
    let names: Vec<&str> = list
        .lines()
        .filter_map(|l| l.trim().strip_prefix("commands::"))
        .map(|l| l.trim_end_matches(','))
        .collect();
    assert_eq!(
        names,
        [
            "list_instances",
            "remove_instance",
            "open_instance",
            "start_sign_in",
            "app_version",
            "open_external",
            "set_badge",
            "desktop_info",
            "sign_out",
            "local_server_state",
            "start_local_server",
            "retry_local_server",
            "remove_local_server",
            "local_server_open",
            "start_options",
            "join_instance",
            "repoint_instance",
            "moved_instance",
            "runner_state",
            "runner_prepare",
            "runner_stop",
            "runner_remove",
            "runner_open_lima",
            "show_switcher",
            "show_current",
            "local_setup_options",
            "connect_ai_tool",
            "cancel_ai_connect",
            "begin_local_setup",
            "decide_local_setup",
            "open_local_setup",
            "open_setup_link",
            "take_local_setup",
            "local_setup_step",
            "local_setup_decision",
            "local_setup_done",
        ]
    );
}

#[test]
fn no_capability_grants_the_notification_plugin_to_a_page() {
    let main = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities/main.json"),
    )
    .unwrap();
    assert!(!main.contains("notification"));
    let caps = code("capabilities.rs");
    assert!(!caps.contains("notification"));
    assert!(!caps.contains("allow-notify"));
}

#[test]
fn the_shell_owns_the_badge_so_the_page_command_only_validates() {
    let text = code("commands.rs");
    let at = text.find("pub fn set_badge").unwrap();
    let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
    assert!(body.contains("badge_value"));
    assert!(!body.contains("set_badge_count"));
    // The one place that sets the platform badge is the app-level sink.
    assert_eq!(code("windows.rs").matches("set_badge_count").count(), 1);
}

#[test]
fn a_click_is_routed_only_from_a_real_notification_action() {
    let app = code("app.rs");
    assert!(app.contains(".on_action("));
    assert!(app.contains("tapped_tag"));
    assert!(app.contains("click::route"));
    // No activation or focus guessing anywhere in the shell.
    for file in ["app.rs", "windows.rs", "tray.rs"] {
        let text = code(file);
        assert!(!text.contains("WindowEvent::Focused"), "{file}");
        if file != "app.rs" {
            assert!(!text.contains("RunEvent::Reopen"), "{file}");
        }
    }
    // A Dock click (OS3h-2) only brings the window back, as at launch; it never routes a click.
    let at = app.find("RunEvent::Reopen").unwrap();
    let arm = &app[at..at + app[at..].find("return;").unwrap()];
    assert!(arm.contains("dispatch_reopen(&shell)"), "{arm}");
    assert!(!arm.contains("click"), "{arm}");
}

#[test]
fn the_badge_is_reapplied_when_a_window_is_created_and_the_tray_shows_the_count() {
    let text = code("windows.rs");
    // The one app window carries the badge: it is reapplied when that window is made.
    let at = text.find("fn window(&self)").unwrap();
    let body = &text[at..at + text[at..].find("\n    }\n").unwrap()];
    assert!(body.contains("WindowBuilder::new"), "{body}");
    assert!(body.contains("self.badge.reapply()"), "{body}");
    assert!(code("tray.rs").contains("unread"));
}

#[test]
fn the_supervisor_starts_after_the_tray_and_follows_the_shell() {
    let text = code("app.rs");
    let tray = text.find("tray::install").unwrap();
    let sync = text.find("supervisor.sync").unwrap();
    assert!(tray < sync);
    assert!(text.contains("set_observer"));
}

#[test]
fn sign_out_is_a_shell_webview_command_and_no_instance_webview_may_call_it() {
    let text = code("commands.rs");
    let at = text.find("pub async fn sign_out").unwrap();
    let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
    assert!(body.contains("require_shell"));
    assert!(!body.contains("require_instance_webview"));
    assert!(body.contains("shell.sign_out("));
    // Static capability: the picker window only; the runtime capability of an instance window
    // never lists it.
    let main = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities/main.json"),
    )
    .unwrap();
    assert!(main.contains("\"allow-sign-out\""));
    assert!(main.contains("\"webviews\": [\"shell\"]"));
    assert!(!main.contains("\"windows\""));
    let caps = code("capabilities.rs");
    let remote_start = caps.find("pub const REMOTE_PERMISSIONS").unwrap();
    let remote = &caps[remote_start..remote_start + caps[remote_start..].find("];").unwrap()];
    assert!(!remote.contains("sign-out"));
    let build_rs =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")).unwrap();
    assert!(build_rs.contains("\"sign_out\""));
    assert!(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("permissions/autogenerated/sign_out.toml")
            .is_file()
    );
}

#[test]
fn the_tray_and_the_picker_offer_sign_out_through_the_shell_only() {
    let tray = code("tray.rs");
    assert!(tray.contains("TrayAction::SignOut"));
    assert!(tray.contains("dispatch_sign_out"));
    let app = code("app.rs");
    assert!(app.contains("commands::sign_out"));
    // The page script offers the button only for a signed-in instance.
    let js =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("../shell-ui/shell.js"))
            .unwrap();
    assert!(js.contains("invoke('sign_out'"));
    assert!(js.contains("item.signed_in"));
}

const LOCAL_SERVER_COMMANDS: [&str; 14] = [
    "local_server_state",
    "start_local_server",
    "retry_local_server",
    "remove_local_server",
    "local_server_open",
    "start_options",
    "join_instance",
    "repoint_instance",
    "moved_instance",
    "runner_state",
    "runner_prepare",
    "runner_stop",
    "runner_remove",
    "runner_open_lima",
];

#[test]
fn the_local_server_commands_are_picker_window_commands_only() {
    let text = code("commands.rs");
    let main = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities/main.json"),
    )
    .unwrap();
    let caps = code("capabilities.rs");
    let remote_start = caps.find("pub const REMOTE_PERMISSIONS").unwrap();
    let remote = &caps[remote_start..remote_start + caps[remote_start..].find("];").unwrap()];
    let build_rs =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")).unwrap();
    for command in LOCAL_SERVER_COMMANDS {
        let at = text
            .find(&format!("fn {command}("))
            .unwrap_or_else(|| panic!("{command} is not a command"));
        let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
        assert!(body.contains("require_shell"), "{command}");
        assert!(!body.contains("require_instance_webview"), "{command}");
        let permission = format!("allow-{}", command.replace('_', "-"));
        assert!(main.contains(&format!("\"{permission}\"")), "{command}");
        assert!(!remote.contains(&permission), "{command} is remote");
        assert!(caps.contains(&format!("\"{permission}\"")), "{command}");
        assert!(build_rs.contains(&format!("\"{command}\"")), "{command}");
        assert!(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("permissions/autogenerated/{command}.toml"))
                .is_file(),
            "{command}: permission file"
        );
    }
    // The removals need the explicit confirmation argument and pass it on.
    let at = text.find("fn remove_local_server(").unwrap();
    let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
    assert!(body.contains("confirmed"));
    assert!(body.contains("remove_local_server(confirmed)"));
    let at = text.find("fn runner_remove(").unwrap();
    let body = &text[at..text[at..].find("\n}\n").map_or(text.len(), |e| at + e)];
    assert!(body.contains("confirmed"));
    assert!(body.contains("runner_remove(confirmed)"));
}

#[test]
fn quit_stops_the_local_server_before_the_app_exits() {
    let text = code("app.rs");
    // Every explicit exit (the tray's "Quit" is `app.exit(0)`) arrives as an exit request with
    // a code: it is held back until the server has stopped, then repeated.
    let run = text.find("RunEvent::ExitRequested").unwrap();
    let stop = run + text[run..].find("stop_local_server").unwrap();
    let exit = run + text[run..].find(".exit(").unwrap();
    assert!(text[run..stop].contains("prevent_exit"));
    assert!(stop < exit, "the app exits before the server is stopped");
    assert_eq!(code("tray.rs").matches("app.exit(0)").count(), 1);
    // Closing a window never stops it: no window event handler touches the server.
    for file in ["windows.rs", "tray.rs"] {
        assert!(!code(file).contains("stop_local_server"), "{file}");
    }
}

#[test]
fn the_local_server_is_attached_and_started_at_app_start() {
    let text = code("app.rs");
    let manage = text.find("app.manage(Arc::clone(&shell))").unwrap();
    let attach = text.find("attach_local_server").unwrap();
    let start = text.find("start_local_at_launch").unwrap();
    assert!(manage < attach && attach < start);
    assert!(text.contains("TokioSpawner"));
    assert!(text.contains("WRAPT_DESKTOP_SERVER_DIR"));
}

#[test]
fn the_add_commands_are_gone_and_join_replaced_them() {
    let commands = code("commands.rs");
    assert!(!commands.contains("fn add_instance("));
    assert!(!commands.contains("fn check_instance("));
    let build_rs =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs")).unwrap();
    assert!(!build_rs.contains("\"add_instance\""));
    assert!(!build_rs.contains("\"check_instance\""));
    for gone in ["add_instance", "check_instance"] {
        assert!(
            !Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("permissions/autogenerated/{gone}.toml"))
                .exists(),
            "{gone}"
        );
    }
    assert!(
        !Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../shell-ui/add.html")
            .exists()
    );
}

#[test]
fn a_join_never_loads_an_invite_in_a_window() {
    // The invite opens through the shell's validated opener; the join code has no window call.
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell/start.rs"))
            .unwrap();
    let join = &text[text.find("pub async fn join_instance").unwrap()..];
    let join = &join[..join.find("\n    }\n").unwrap()];
    assert!(join.contains("self.open_external(&url)"));
    assert!(!join.contains("show_instance"));
    assert!(!join.contains("show_page"));
}

#[test]
fn the_window_asks_the_shell_first_and_the_local_login_is_decided_by_the_shell() {
    let text = code("windows.rs");
    let nav = text.find(".on_navigation(move |target|").unwrap();
    let body = &text[nav..nav + text[nav..].find(".on_new_window").unwrap()];
    assert!(body.contains("shell.decide_navigation(&nav_id, target)"));
    assert!(body.contains("is_local_instance"));
    assert!(body.contains("on_local_login_navigation"));
    // The navigation that decided is always cancelled; the allowance loads it again.
    assert!(body.contains("false"));
    // The options are read by the shell's client, never by the page or the webview.
    let api = code("api.rs");
    assert!(api.contains("/auth/options"));
}

#[test]
fn a_repoint_fences_before_it_reads_the_token_and_never_touches_the_local_server() {
    let text =
        std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/shell/repoint.rs"))
            .unwrap();
    let body = &text[text.find("pub async fn repoint_instance").unwrap()..];
    let lock = body.find("self.instance_lock(id)").unwrap();
    let fence = body.find("self.bump_generation(id)").unwrap();
    let cancel = body.find("drop_instance(id)").unwrap();
    let store = body.find(".repoint(id, &origin)").unwrap();
    let token = body.find("self.tokens.get(id)").unwrap();
    let revoke = body.find("revoke_current(&current.origin").unwrap();
    assert!(lock < cancel && lock < fence, "the lock is taken first");
    assert!(
        cancel < token && fence < token,
        "the fence comes before the token is read"
    );
    assert!(
        store < revoke,
        "the revoke goes to the old origin, kept in `current`"
    );
    // The server and its record are not this function's business (D2, D4).
    for forbidden in [
        "stop_local_server",
        "remove_local_server",
        "Record::",
        "control.",
    ] {
        assert!(!text.contains(forbidden), "{forbidden}");
    }
}

// --- T12: every command is registered everywhere, and who may call it ---

fn text(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path)).unwrap()
}

/// The names in the `generate_handler!` list of `app.rs`.
fn handler_names() -> Vec<String> {
    let app = code("app.rs");
    let start = app.find("generate_handler![").unwrap();
    let list = &app[start..start + app[start..].find("])").unwrap()];
    list.lines()
        .filter_map(|l| l.trim().strip_prefix("commands::"))
        .map(|l| l.trim_end_matches(',').to_owned())
        .collect()
}

fn quoted_in(block: &str) -> Vec<String> {
    block
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The quoted names of `const <name>` up to its closing `];`.
fn const_list(source: &str, name: &str) -> Vec<String> {
    let at = source.find(&format!("const {name}")).unwrap();
    let rest = &source[at..];
    // Skip the type: the list starts at the first `[` after the `=`.
    let eq = rest.find("= ").unwrap();
    let list = &rest[eq + rest[eq..].find('[').unwrap()..];
    quoted_in(&list[..list.find("];").unwrap()])
}

#[test]
fn every_handler_is_in_build_rs_capabilities_and_has_a_permission_file_and_one_grant() {
    let handlers = handler_names();
    assert!(handlers.len() >= 22);
    let build_rs = const_list(&text("build.rs"), "COMMANDS");
    let caps = code("capabilities.rs");
    let all = const_list(&caps, "ALL_COMMANDS");
    let picker = const_list(&caps, "PICKER_PERMISSIONS");
    let remote = const_list(&caps, "REMOTE_PERMISSIONS");
    let local = const_list(&caps, "LOCAL_PERMISSIONS");
    let main: serde_json::Value = serde_json::from_str(&text("capabilities/main.json")).unwrap();
    let granted: Vec<String> = main["permissions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().to_owned())
        .collect();
    let mut sorted = handlers.clone();
    sorted.sort();
    for (name, list) in [("build.rs", &build_rs), ("ALL_COMMANDS", &all)] {
        let mut list = list.clone();
        list.sort();
        assert_eq!(list, sorted, "{name} and generate_handler! differ");
    }
    for command in &handlers {
        let permission = format!("allow-{}", command.replace('_', "-"));
        let in_picker = picker.contains(&permission);
        let in_remote = remote.contains(&permission);
        let in_local = local.contains(&permission);
        assert_eq!(
            [in_picker, in_remote, in_local]
                .iter()
                .filter(|in_list| **in_list)
                .count(),
            1,
            "{command}: it must belong to exactly one of the picker, instance and local lists"
        );
        // The static file grants the picker list and nothing else.
        assert_eq!(granted.contains(&permission), in_picker, "{command}");
        assert!(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("permissions/autogenerated/{command}.toml"))
                .is_file(),
            "{command}: permission file"
        );
    }
    assert_eq!(picker.len(), granted.len());
    // No file in permissions/ belongs to a command that is gone.
    let files =
        std::fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("permissions/autogenerated"))
            .unwrap()
            .count();
    assert_eq!(files, handlers.len());
    // The instance webviews may call exactly these four, and the instance capability is made of
    // that list alone.
    assert_eq!(
        remote,
        [
            "allow-open-external",
            "allow-set-badge",
            "allow-desktop-info",
            "allow-show-switcher"
        ]
    );
    let at = caps.find("pub fn instance_capability").unwrap();
    let body = &caps[at..at + caps[at..].find("\n}\n").unwrap()];
    assert!(body.contains("for permission in REMOTE_PERMISSIONS.iter().chain(setup)"));
    assert!(body.contains("if local { &LOCAL_PERMISSIONS } else { &[] }"));
    assert_eq!(body.matches(".permission(").count(), 1, "{body}");
    // The local setup page's four, and only those, are the local list.
    assert_eq!(
        local,
        [
            "allow-take-local-setup",
            "allow-local-setup-step",
            "allow-local-setup-decision",
            "allow-local-setup-done"
        ]
    );
    // The window passes whether the entry is the local one, from the entry itself.
    let windows = code("windows.rs");
    assert!(windows.contains("instance.local,"));
}

/// The commands of the local Wrapt's own setup page (granted only to its webview).
const LOCAL_SETUP_PAGE_COMMANDS: [&str; 4] = [
    "take_local_setup",
    "local_setup_step",
    "local_setup_decision",
    "local_setup_done",
];

#[test]
fn the_picker_commands_check_the_shell_webview_and_the_remote_ones_check_the_instance() {
    let commands = code("commands.rs");
    for command in handler_names() {
        let at = commands
            .find(&format!("fn {command}("))
            .unwrap_or_else(|| panic!("{command} is not in commands.rs"));
        let body = &commands[at..commands[at..]
            .find("\n}\n")
            .map_or(commands.len(), |e| at + e)];
        let remote = [
            "open_external",
            "set_badge",
            "desktop_info",
            "show_switcher",
        ]
        .contains(&command.as_str());
        let local = LOCAL_SETUP_PAGE_COMMANDS.contains(&command.as_str());
        assert_eq!(
            body.contains("require_instance_webview"),
            remote,
            "{command}"
        );
        assert_eq!(
            body.contains("require_local_webview(&webview, &shell)"),
            local,
            "{command}"
        );
        assert_eq!(
            body.contains("require_shell"),
            !remote && !local,
            "{command}"
        );
    }
    // The local check is the instance's own entry being the local one, read from the store.
    let at = commands.find("fn require_local_webview(").unwrap();
    let body = &commands[at..at + commands[at..].find("\n}\n").unwrap()];
    assert!(body.contains("instance_id_of(webview.label())"), "{body}");
    assert!(body.contains("shell.is_local_instance(id)"), "{body}");
    // Any other caller gets `null` from `take_local_setup`, never an answer.
    let at = commands.find("fn take_local_setup(").unwrap();
    let body = &commands[at..at + commands[at..].find("\n}\n").unwrap()];
    assert!(body.contains("return Ok(None);"), "{body}");
}

/// The body of the method `fn name` in `text` (searched from `from`), up to its closing brace
/// at the indentation of an `impl` block's methods.
fn method_body_from<'a>(text: &'a str, from: usize, name: &str) -> &'a str {
    let at = from
        + text[from..]
            .find(&format!("fn {name}("))
            .unwrap_or_else(|| panic!("no fn {name}"));
    let end = text[at..].find("\n    }\n").map_or(text.len(), |e| at + e);
    &text[at..end]
}

fn method_body<'a>(text: &'a str, name: &str) -> &'a str {
    method_body_from(text, 0, name)
}

#[test]
fn a_hidden_load_never_changes_the_front() {
    // The local setup page runs behind the "Setting up" page (D2): the host builds or navigates
    // the webview, and nothing in that path shows a webview, focuses one or makes a window.
    let windows = code("windows.rs");
    let body = method_body(&windows, "load_instance_hidden");
    for forbidden in [
        "apply_front",
        "show_wrapt",
        "show_page",
        ".show()",
        "set_focus",
        "unminimize",
        "self.window()",
        "screen",
    ] {
        assert!(
            !body.contains(forbidden),
            "load_instance_hidden: {forbidden}"
        );
    }
    assert!(
        body.contains("get_window(WINDOW_LABEL)"),
        "no window is made"
    );
    assert!(body.contains("webview.hide()"));
    let lock = body.find("lock(&self.transition)").unwrap();
    assert!(lock < body.rfind("still_wanted()").unwrap());
    // The shell uses it for the setup page and nothing else, with the ticket of the navigation
    // that started the server.
    let setup = code("shell/setup.rs");
    let setup = setup.split("#[cfg(test)]").next().unwrap();
    let load = method_body(setup, "load_local_setup");
    assert!(load.contains(".load_instance_hidden(&instance, &url, &|| self.is_latest(ticket))"));
    assert!(!load.contains("show_instance"));
    // The end of a setup stays hidden too: only Continue, an ordinary open, takes the front.
    assert!(!setup.contains("Show::Front"));
    let done = method_body(setup, "local_setup_done");
    assert!(done.contains("Show::InPlace"));
    let go_on = method_body(setup, "open_local_setup");
    assert!(go_on.contains("self.open_instance(&id, None)"));
    for file in [
        "shell.rs",
        "shell/local.rs",
        "shell/start.rs",
        "app.rs",
        "commands.rs",
    ] {
        assert!(!code(file).contains(".load_instance_hidden("), "{file}");
    }
    // A new setup with answers loads the page hidden; without answers it opens the web wizard.
    let local = code("shell/local.rs");
    let begin = method_body(&local, "begin_local_claimed");
    let hidden = begin.find("self.load_local_setup(&id, ticket)").unwrap();
    let wizard = begin
        .find("self.open_instance(&id, new_setup.then_some(SETUP_NEW_PATH))")
        .unwrap();
    assert!(begin[..hidden].contains("new_setup && self.setup_waiting()"));
    assert!(hidden < wizard);
    // Every start the person asks for is claimed once: Tauri sends a command again when the
    // page it leaves cuts its request off, and a second start would give the setup up.
    let claimed = method_body(&local, "begin_local");
    assert!(
        claimed.find("self.claim_local_start()").unwrap()
            < claimed.find("self.begin_local_claimed(explicit)").unwrap()
    );
    let continued = method_body(setup, "begin_local_setup");
    let claim = continued.find("self.claim_local_start()").unwrap();
    assert!(
        claim < continued.find("lock(&self.setup)").unwrap(),
        "claimed before the answers change"
    );
    assert!(claim < continued.find("self.begin_local_claimed(true)").unwrap());
    assert!(!continued.contains("self.begin_local("));
    assert_eq!(
        local.matches("begin_local_claimed(").count(),
        2,
        "its definition and begin_local"
    );
}

#[test]
fn the_credentials_are_never_logged_or_written_by_the_app() {
    // The logins Connect gets live in memory (a `Secret`, whose debug print is redacted) until
    // the local page takes them; the one file is Codex's own `auth.json` in a private directory
    // that is removed (D6).
    for file in ["ai_tools.rs", "shell/setup.rs"] {
        let text = code(file);
        let shipped = text.split("#[cfg(test)]").next().unwrap();
        for forbidden in [
            "println!",
            "eprintln!",
            "print!",
            "dbg!",
            "log::",
            "tracing::",
            "fs::write",
            "File::create",
            "OpenOptions",
            "write_all",
            "Serialize)]\npub struct Credential",
        ] {
            assert!(!shipped.contains(forbidden), "{file}: {forbidden}");
        }
    }
    let tools = code("ai_tools.rs");
    assert!(tools.contains("pub secret: Secret,"));
    assert!(tools.contains("builder.mode(0o700)"));
    let private = method_body_from(
        &tools,
        tools.find("impl Drop for PrivateDir").unwrap(),
        "drop",
    );
    assert!(private.contains("remove_dir_all(&self.0)"), "{private}");
    assert!(tools.contains("\"cli_auth_credentials_store=\\\"file\\\"\""));
    assert!(tools.contains(".env(\"CODEX_HOME\", home.path())"));
    let setup = code("shell/setup.rs");
    assert!(setup.contains(".field(\"secret\", &\"<redacted>\")"));
    // The setup commands print nothing either.
    let commands = code("commands.rs");
    assert!(!commands.contains("println!"));
    assert!(!commands.contains("eprintln!"));
    // Leftovers of a crash go at app start, before anything else reads the app's data.
    let app = code("app.rs");
    let clean = app.find("ai_tools::clean_tmp(&data_dir)").unwrap();
    assert!(clean < app.find("InstanceStore::open(").unwrap());
}

// --- T12: no work package or document name in anything a person can read ---

/// The contents of the string literals of Rust source (escapes kept as written).
fn string_literals(source: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                let mut literal = String::new();
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            literal.push(c);
                            if let Some(next) = chars.next() {
                                literal.push(next);
                            }
                        }
                        '"' => break,
                        _ => literal.push(c),
                    }
                }
                out.push(literal);
            }
            // A character literal such as '"' must not open a string.
            '\'' => {
                let rest: String = chars.clone().take(3).collect();
                if rest.starts_with("\"'") {
                    chars.next();
                    chars.next();
                }
            }
            _ => {}
        }
    }
    out
}

/// The first place a work package or a document is named: `OV3`, `OS3h`, `PL2`, `ADR-0125`,
/// `PRD-11`.
pub fn names_a_package(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    for i in 0..chars.len() {
        let before_ok = i == 0 || !chars[i - 1].is_alphanumeric();
        let here = |s: &str| {
            s.chars()
                .enumerate()
                .all(|(k, c)| chars.get(i + k) == Some(&c))
        };
        let after = |n: usize| chars.get(i + n).copied();
        if before_ok {
            for prefix in ["OV", "OS", "PL"] {
                if here(prefix) && after(2).is_some_and(|c| c.is_ascii_digit()) {
                    return Some(chars[i..(i + 6).min(chars.len())].iter().collect());
                }
            }
            for prefix in ["ADR-", "PRD-"] {
                if here(prefix) {
                    return Some(chars[i..(i + 8).min(chars.len())].iter().collect());
                }
            }
        }
    }
    None
}

#[test]
fn the_package_name_finder_finds_what_it_should_and_nothing_else() {
    for bad in [
        "OV3", "see OS3h", "(OV4b)", "PL2 says", "ADR-0125", "PRD-11",
    ] {
        assert!(names_a_package(bad).is_some(), "{bad}");
    }
    for fine in [
        "Open the PRODUCT",
        "Wrapt is OVER",
        "OSX",
        "POV3",
        "Use this Mac as a runner",
        "ADR",
        "PLUS 1",
    ] {
        assert_eq!(names_a_package(fine), None, "{fine}");
    }
}

fn rust_sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut out = Vec::new();
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(&root).unwrap().display().to_string();
            if path.is_dir() {
                // The tests of the shell are not shipped.
                if name != "shell/tests" {
                    dirs.push(path);
                }
            } else if name.ends_with(".rs")
                && !name.ends_with("_tests.rs")
                && name != "shell/tests.rs"
            {
                let source = std::fs::read_to_string(&path).unwrap();
                // Without comments, and without the unit tests that close the file.
                let source: String = source
                    .lines()
                    .filter(|l| !l.trim_start().starts_with("//"))
                    .collect::<Vec<_>>()
                    .join("\n");
                let shipped = source
                    .split("#[cfg(test)]")
                    .next()
                    .unwrap_or_default()
                    .to_owned();
                out.push((name, shipped));
            }
        }
    }
    assert!(out.len() > 20);
    out
}

#[test]
fn no_user_facing_text_in_rust_names_a_package_or_a_document() {
    // Every string of the shipped code: the pages' notices, the shell's errors, the tray, the
    // runner mode's messages. A log line or a test name has no reason to carry one either.
    for (name, source) in rust_sources() {
        for literal in string_literals(&source) {
            assert_eq!(
                names_a_package(&literal),
                None,
                "{name}: {literal:?} names a work package or a document"
            );
        }
    }
}

#[test]
fn the_runner_mode_can_only_produce_a_docker_runner_and_is_wired_where_it_may_run() {
    for file in ["runnermode.rs", "lima.rs", "runnersys.rs"] {
        let text = code(file);
        assert!(!text.contains("\"host\""), "{file}");
        assert!(!text.contains("--kind\", \"lima"), "{file}");
    }
    let lima = code("lima.rs");
    assert!(lima.contains("pub const RUNNER_KIND: &str = \"docker\""));
    assert_eq!(
        lima.matches("RUNNER_KIND").count(),
        2,
        "the one use of the kind"
    );
    assert!(code("runnermode.rs").contains("option_env!(\"WRAPT_DESKTOP_THREAD_IMAGE\")"));
    // The template is written for its owner alone.
    assert!(code("runnersys.rs").contains("0o600"));
    // Never on Windows.
    let app = code("app.rs");
    let at = app.find("shell.attach_runner(").unwrap();
    assert!(app[..at].contains("Platform::current() != Platform::Windows"));
    // The runner commands run only through the trait, never a shell.
    for file in ["runnermode.rs", "runnersys.rs", "lima.rs"] {
        let text = code(file);
        for forbidden in ["\"sh\"", "\"bash\", \"-c\"", "\"-c\""] {
            assert!(!text.contains(forbidden), "{file}: {forbidden}");
        }
    }
}

#[test]
fn the_windows_bundle_carries_the_shells_notices_where_the_other_bundles_do() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let root = manifest.join("../../..");
    let config: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(manifest.join("tauri.release.windows.conf.json")).unwrap(),
    )
    .unwrap();
    let resources = config["bundle"]["resources"]
        .as_object()
        .expect("bundle.resources is a source-to-target map");
    let notices: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(root.join("dev/licences/notices.json")).unwrap(),
    )
    .unwrap();
    // The shell's crates, and the web app's code and fonts in the bundled setup screens.
    for artifact in ["desktop", "web"] {
        let output = notices["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == artifact)
            .and_then(|a| a["output"].as_str())
            .expect("the artifact");
        let place = format!("notices/{artifact}/THIRD_PARTY_NOTICES.md");
        let (source, _) = resources
            .iter()
            .find(|(_, target)| target.as_str() == Some(&place))
            .unwrap_or_else(|| panic!("no resource lands at {place}"));
        let source = manifest.join(source);
        assert!(source.is_file(), "{} exists", source.display());
        assert_eq!(
            source.canonicalize().unwrap(),
            root.join(output).canonicalize().unwrap(),
            "the source is the artifact's output"
        );
    }
}
