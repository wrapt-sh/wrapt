/// The app commands. Each gets an `allow-<name>` permission; a capability grants it to a webview.
/// Keep in step with `src/capabilities.rs` (a test checks both lists).
const COMMANDS: &[&str] = &[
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
];

/// The setup screens, built from the web app into the local pages (`pnpm --filter web build:app`).
const SETUP_PAGE: &str = "../shell-ui/setup/index.html";

fn main() {
    // The pages are embedded when the crate is compiled.
    println!("cargo:rerun-if-changed=../shell-ui");
    if !std::path::Path::new(SETUP_PAGE).is_file() {
        let missing = "the setup screens are not built: run `pnpm --filter web build:app`";
        // Never a release whose first page is missing; a check or a test of the crate goes on.
        assert!(
            std::env::var("PROFILE").as_deref() != Ok("release"),
            "{missing}"
        );
        println!("cargo:warning={missing}");
    }
    tauri_build::try_build(
        tauri_build::Attributes::new()
            .app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)),
    )
    .unwrap_or_else(|e| panic!("tauri build failed: {e:#}"));
}
