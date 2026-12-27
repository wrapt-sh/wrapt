//! What a webview may call. The app has one window (OS3h-2) holding the shell's local webview and
//! one webview per instance, so every grant names a webview, never the window: the static
//! capability (`capabilities/main.json`) is for the local `shell` webview only; an instance webview
//! gets a runtime capability that names its own origin and its own label and exactly four
//! permissions, plus the four of the local setup page when its entry is the Wrapt on this
//! computer.

use tauri::ipc::CapabilityBuilder;

use crate::origin::Origin;

/// The label of the one app window.
pub const WINDOW_LABEL: &str = "main";

/// The label of the shell's local webview (Start, the Wrapt list and the other local pages).
pub const SHELL_LABEL: &str = "shell";

/// Every app command (the list in `build.rs` mirrors it).
pub const ALL_COMMANDS: [&str; 36] = [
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

/// What the shell's local webview may call.
pub const PICKER_PERMISSIONS: [&str; 28] = [
    "allow-list-instances",
    "allow-remove-instance",
    "allow-open-instance",
    "allow-start-sign-in",
    "allow-app-version",
    "allow-sign-out",
    "allow-local-server-state",
    "allow-start-local-server",
    "allow-retry-local-server",
    "allow-remove-local-server",
    "allow-local-server-open",
    "allow-start-options",
    "allow-join-instance",
    "allow-repoint-instance",
    "allow-moved-instance",
    "allow-runner-state",
    "allow-runner-prepare",
    "allow-runner-stop",
    "allow-runner-remove",
    "allow-runner-open-lima",
    "allow-show-current",
    "allow-local-setup-options",
    "allow-connect-ai-tool",
    "allow-cancel-ai-connect",
    "allow-begin-local-setup",
    "allow-decide-local-setup",
    "allow-open-local-setup",
    "allow-open-setup-link",
];

/// What a page loaded from an instance may call: nothing else.
pub const REMOTE_PERMISSIONS: [&str; 4] = [
    "allow-open-external",
    "allow-set-badge",
    "allow-desktop-info",
    "allow-show-switcher",
];

/// What the webview of the Wrapt on this computer may call besides: its setup page takes the
/// answers, reports its steps, reads the person's decision and says it is done. Never granted to
/// any other instance; each command also checks the caller in Rust.
pub const LOCAL_PERMISSIONS: [&str; 4] = [
    "allow-take-local-setup",
    "allow-local-setup-step",
    "allow-local-setup-decision",
    "allow-local-setup-done",
];

/// The URL pattern of an origin: its own text plus any path. An IPv6 literal's `[`, `]` and `:`
/// are pattern syntax, so they are escaped.
#[must_use]
pub fn remote_pattern(origin: &Origin) -> String {
    let (scheme, rest) = origin.as_str().split_once("://").unwrap_or(("", ""));
    let escaped = if rest.starts_with('[') {
        let (host, port) = rest.split_once(']').map_or((rest, ""), |(h, p)| (h, p));
        let host = format!("{host}]");
        let host: String = host
            .chars()
            .flat_map(|c| match c {
                '[' | ']' | ':' => vec!['\\', c],
                _ => vec![c],
            })
            .collect();
        format!("{host}{port}")
    } else {
        rest.to_owned()
    };
    format!("{scheme}://{escaped}/*")
}

/// The runtime capability of one instance webview: remote = that origin only, webview = that label
/// only (never the window, which also holds the shell's webview and the other instances'), never
/// local pages. `local`: the entry is the Wrapt on this computer, whose setup page also gets
/// [`LOCAL_PERMISSIONS`].
#[must_use]
pub fn instance_capability(label: &str, origin: &Origin, local: bool) -> CapabilityBuilder {
    let mut builder = CapabilityBuilder::new(format!("instance-{label}"))
        .local(false)
        .remote(remote_pattern(origin))
        .webview(label);
    let setup: &[&str] = if local { &LOCAL_PERMISSIONS } else { &[] };
    for permission in REMOTE_PERMISSIONS.iter().chain(setup) {
        builder = builder.permission(*permission);
    }
    builder
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use tauri::ipc::RuntimeCapability as _;
    use tauri::utils::acl::capability::{Capability, CapabilityFile, PermissionEntry};

    fn built(label: &str, origin: &str) -> Capability {
        built_as(label, origin, false)
    }

    fn built_as(label: &str, origin: &str, local: bool) -> Capability {
        let origin = Origin::parse(origin).expect("origin");
        match instance_capability(label, &origin, local).build() {
            CapabilityFile::Capability(c) => c,
            _ => panic!("not a single capability"),
        }
    }

    fn granted(cap: &Capability) -> Vec<String> {
        cap.permissions
            .iter()
            .map(|p| match p {
                PermissionEntry::PermissionRef(id) => id.get().to_owned(),
                PermissionEntry::ExtendedPermission { .. } => panic!("scoped permission"),
            })
            .collect()
    }

    fn static_files() -> Vec<(String, serde_json::Value)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("capabilities");
        let mut files = Vec::new();
        for entry in std::fs::read_dir(&dir).expect("capabilities dir") {
            let path = entry.expect("entry").path();
            let text = std::fs::read_to_string(&path).expect("read");
            let json = serde_json::from_str(&text).expect("json");
            files.push((path.display().to_string(), json));
        }
        assert!(!files.is_empty(), "no static capability files");
        files
    }

    #[test]
    fn static_capabilities_are_local_shell_webview_only_with_picker_permissions() {
        for (name, json) in static_files() {
            let object = json.as_object().expect("object");
            assert!(
                !object.contains_key("remote"),
                "{name} has a remote section"
            );
            // A window grant would reach every webview in the one window, the instances' too.
            assert!(!object.contains_key("windows"), "{name} names a window");
            assert_ne!(object.get("local"), Some(&serde_json::Value::Bool(false)));
            let webviews = object["webviews"].as_array().expect("webviews");
            assert_eq!(
                webviews,
                &[serde_json::json!(SHELL_LABEL)],
                "{name} webviews"
            );
            let permissions = object["permissions"].as_array().expect("permissions");
            assert!(!permissions.is_empty());
            for permission in permissions {
                let permission = permission.as_str().expect("permission is a plain string");
                assert!(
                    PICKER_PERMISSIONS.contains(&permission),
                    "{name}: {permission} is outside the picker allow-list"
                );
            }
        }
    }

    #[test]
    fn the_static_file_grants_every_picker_permission() {
        let (_, json) = &static_files()[0];
        let granted: Vec<&str> = json["permissions"]
            .as_array()
            .expect("permissions")
            .iter()
            .filter_map(|p| p.as_str())
            .collect();
        for permission in PICKER_PERMISSIONS {
            assert!(granted.contains(&permission), "{permission} missing");
        }
    }

    #[test]
    fn runtime_capability_has_exactly_the_four_permissions_for_one_origin_and_webview() {
        let cap = built("inst-abc", "https://work.example");
        let permissions: Vec<String> = cap
            .permissions
            .iter()
            .map(|p| match p {
                PermissionEntry::PermissionRef(id) => id.get().to_owned(),
                PermissionEntry::ExtendedPermission { .. } => panic!("scoped permission"),
            })
            .collect();
        assert_eq!(permissions, REMOTE_PERMISSIONS);
        let remote = cap.remote.expect("remote");
        assert_eq!(remote.urls, vec!["https://work.example/*".to_owned()]);
        assert_eq!(cap.webviews, vec!["inst-abc".to_owned()]);
        assert!(
            cap.windows.is_empty(),
            "never the window, which holds other webviews"
        );
        assert!(!cap.local);
    }

    #[test]
    fn no_picker_command_is_in_the_instance_capability() {
        let cap = built("inst-abc", "https://work.example");
        let granted: Vec<String> = cap
            .permissions
            .iter()
            .map(|p| match p {
                PermissionEntry::PermissionRef(id) => id.get().to_owned(),
                PermissionEntry::ExtendedPermission { .. } => panic!("scoped permission"),
            })
            .collect();
        for permission in PICKER_PERMISSIONS {
            assert!(
                !granted.iter().any(|g| g == permission),
                "{permission} is in an instance window's capability"
            );
        }
        // The local server, start, join, re-point and runner commands are all picker ones.
        for name in [
            "runner-state",
            "runner-prepare",
            "runner-stop",
            "runner-remove",
            "runner-open-lima",
            "start-local-server",
            "join-instance",
            "repoint-instance",
            "start-options",
        ] {
            assert!(
                PICKER_PERMISSIONS.contains(&format!("allow-{name}").as_str()),
                "{name}"
            );
        }
    }

    #[test]
    fn runtime_capability_keeps_the_port_of_the_origin() {
        let cap = built("inst-x", "http://localhost:8080");
        assert_eq!(
            cap.remote.expect("remote").urls,
            ["http://localhost:8080/*"]
        );
    }

    #[test]
    fn the_lists_agree_with_each_other_and_with_build_rs() {
        let kebab = |c: &str| format!("allow-{}", c.replace('_', "-"));
        let mut from_commands: Vec<String> = ALL_COMMANDS.iter().map(|c| kebab(c)).collect();
        let mut from_lists: Vec<String> = PICKER_PERMISSIONS
            .iter()
            .chain(REMOTE_PERMISSIONS.iter())
            .chain(LOCAL_PERMISSIONS.iter())
            .map(|p| (*p).to_owned())
            .collect();
        from_commands.sort();
        from_lists.sort();
        assert_eq!(from_commands, from_lists);
        let build_rs = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("build.rs"),
        )
        .expect("build.rs");
        for command in ALL_COMMANDS {
            assert!(build_rs.contains(&format!("\"{command}\"")), "{command}");
        }
    }

    #[test]
    fn the_setup_page_commands_go_to_the_local_wrapts_webview_only() {
        // The local Wrapt's webview: the four of every instance, then the four of its setup page.
        let local = built_as("inst-local", "http://127.0.0.1:7300", true);
        let expected: Vec<&str> = REMOTE_PERMISSIONS
            .iter()
            .chain(LOCAL_PERMISSIONS.iter())
            .copied()
            .collect();
        assert_eq!(granted(&local), expected);
        assert_eq!(local.webviews, vec!["inst-local".to_owned()]);
        assert_eq!(
            local.remote.expect("remote").urls,
            ["http://127.0.0.1:7300/*"]
        );
        // Any other instance never gets them, whatever its address.
        for origin in ["https://work.example", "http://127.0.0.1:7300"] {
            let other = granted(&built("inst-other", origin));
            for permission in LOCAL_PERMISSIONS {
                assert!(!other.iter().any(|g| g == permission), "{permission}");
            }
        }
        // The lists do not overlap: no remote page, and not the shell's own pages.
        for permission in LOCAL_PERMISSIONS {
            assert!(!REMOTE_PERMISSIONS.contains(&permission), "{permission}");
            assert!(!PICKER_PERMISSIONS.contains(&permission), "{permission}");
        }
        let (_, json) = &static_files()[0];
        let text = json.to_string();
        for permission in LOCAL_PERMISSIONS {
            assert!(!text.contains(permission), "{permission} in main.json");
        }
        for name in [
            "local-setup-options",
            "connect-ai-tool",
            "cancel-ai-connect",
            "begin-local-setup",
            "decide-local-setup",
            "open-local-setup",
            "open-setup-link",
        ] {
            let permission = format!("allow-{name}");
            assert!(PICKER_PERMISSIONS.contains(&permission.as_str()), "{name}");
            assert!(
                text.contains(&permission),
                "{name} not granted to the shell"
            );
        }
    }

    #[test]
    fn sign_out_is_a_picker_permission_and_never_a_remote_one() {
        assert!(PICKER_PERMISSIONS.contains(&"allow-sign-out"));
        assert!(!REMOTE_PERMISSIONS.contains(&"allow-sign-out"));
        let cap = built("inst-abc", "https://work.example");
        let granted = format!("{:?}", cap.permissions);
        assert!(!granted.contains("sign-out"));
        let (_, json) = &static_files()[0];
        assert!(
            json["permissions"]
                .as_array()
                .expect("permissions")
                .contains(&serde_json::json!("allow-sign-out"))
        );
    }

    #[test]
    fn the_remote_pattern_matches_only_its_own_origin() {
        use tauri::utils::url::UrlPattern;
        for origin in [
            "https://work.example",
            "https://work.example:8443",
            "http://localhost:8080",
            "http://127.0.0.1:3000",
            "http://[::1]:3000",
        ] {
            let cap = built("inst-x", origin);
            let url = &cap.remote.expect("remote").urls[0];
            let pattern: UrlPattern = url.parse().unwrap_or_else(|e| panic!("{origin}: {e:?}"));
            let inside = tauri::Url::parse(&format!("{origin}/t/T-1?a=1#b")).expect("url");
            assert!(pattern.test(&inside), "{origin} must match itself");
            let root = tauri::Url::parse(&format!("{origin}/")).expect("url");
            assert!(pattern.test(&root), "{origin} root");
            for other in [
                "https://evil.example/",
                "https://work.example.evil.example/",
                "https://work.example:9999/",
                "http://work.example/",
                "https://sub.work.example/",
                "http://localhost:9090/",
            ] {
                if other.starts_with(origin) && other.len() == origin.len() + 1 {
                    continue;
                }
                let other = tauri::Url::parse(other).expect("url");
                assert!(!pattern.test(&other), "{origin} must not match {other}");
            }
        }
    }
}
