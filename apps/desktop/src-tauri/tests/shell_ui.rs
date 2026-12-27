//! The local pages: they exist, they load nothing from the network and nothing external.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

use wrapt_desktop_lib::origin::Origin;
use wrapt_desktop_lib::pages::{Notice, Page, SETUP_FILE};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn ui_dir() -> PathBuf {
    let conf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("tauri.conf.json")).unwrap())
            .unwrap();
    let dist = conf["build"]["frontendDist"].as_str().unwrap();
    root().join(dist).canonicalize().unwrap()
}

fn files() -> Vec<(String, String)> {
    let dir = ui_dir();
    let mut out = Vec::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        let path = entry.unwrap().path();
        // The setup bundle, checked by tests of its own.
        if path.is_dir() {
            continue;
        }
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        out.push((name, std::fs::read_to_string(&path).unwrap()));
    }
    out
}

#[test]
fn every_page_the_shell_can_show_exists() {
    let dir = ui_dir();
    let pages = [
        Page::Picker,
        Page::Start,
        Page::Join { origin: None },
        Page::Offline { name: "x".into() },
        Page::Notice(Notice::InvalidLink),
        Page::UpdateRequired {
            required: "1.0.0".into(),
            current: "0.1.0".into(),
        },
        Page::Join {
            origin: Some(Origin::parse("https://work.example").unwrap()),
        },
        Page::Starting,
        Page::ServerFailed,
    ];
    // Opened by the picker's menu, with the entry's id in the query, and from Start.
    for linked in ["address.html", "runner.html"] {
        assert!(dir.join(linked).is_file(), "{linked} is missing");
    }
    for page in pages {
        assert!(
            dir.join(page.file()).is_file(),
            "{} is missing (the setup screens: `pnpm --filter web build:app`)",
            page.file()
        );
    }
}

#[test]
fn local_references_exist() {
    let dir = ui_dir();
    for (name, text) in files() {
        if !name.ends_with(".html") {
            continue;
        }
        for attr in ["href=\"", "src=\""] {
            for part in text.split(attr).skip(1) {
                let target = part.split('"').next().unwrap();
                assert!(
                    !target.contains("://") && !target.starts_with("//"),
                    "{name}: {target} is not local"
                );
                let file = target.split(['?', '#']).next().unwrap();
                assert!(dir.join(file).is_file(), "{name}: {file} does not exist");
            }
        }
    }
}

#[test]
fn no_page_loads_an_external_resource_or_uses_the_network() {
    let forbidden_calls = [
        "fetch(",
        "XMLHttpRequest",
        "WebSocket",
        "EventSource",
        "sendBeacon",
        "import(",
        "importScripts",
        "eval(",
        "innerHTML",
        "outerHTML",
        "insertAdjacentHTML",
        "document.write",
        "node_modules",
    ];
    for (name, text) in files() {
        let lower = text.to_ascii_lowercase();
        for marker in [
            "src=\"http",
            "href=\"http",
            "src=\"//",
            "href=\"//",
            "action=\"",
            "src='http",
            "href='http",
        ] {
            assert!(!lower.contains(marker), "{name}: {marker}");
        }
        for (i, _) in lower.match_indices("url(") {
            let inner = lower[i + 4..].trim_start_matches(['"', '\'', ' ']);
            assert!(
                !inner.starts_with("http") && !inner.starts_with("//"),
                "{name}: external url()"
            );
        }
        assert!(!lower.contains("@import"), "{name}: @import");
        if name.ends_with(".js") {
            for call in forbidden_calls {
                assert!(!text.contains(call), "{name}: {call}");
            }
        }
    }
}

#[test]
fn every_html_page_has_a_strict_content_security_policy() {
    for (name, text) in files() {
        if !name.ends_with(".html") {
            continue;
        }
        assert!(
            text.contains("http-equiv=\"Content-Security-Policy\""),
            "{name}"
        );
        assert!(text.contains("default-src 'none'"), "{name}");
        assert!(!text.contains("unsafe-inline"), "{name}");
        assert!(!text.contains("unsafe-eval"), "{name}");
        // No inline script or style: only the two local files.
        assert!(!text.contains("<script>"), "{name}");
        assert!(!text.contains("style=\""), "{name}");
    }
}

#[test]
fn the_tauri_config_keeps_the_hardening_the_plan_asks_for() {
    let conf: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(root().join("tauri.conf.json")).unwrap())
            .unwrap();
    assert_eq!(conf["app"]["withGlobalTauri"], true);
    assert_eq!(conf["app"]["windows"], serde_json::json!([]));
    assert!(conf["plugins"].get("updater").is_none());
    assert_eq!(
        conf["plugins"]["deep-link"]["desktop"]["schemes"],
        serde_json::json!(["wrapt", "workplace"]) // legacy (ADR-0124): removed in WR3
    );
}

fn text_of(name: &str) -> String {
    std::fs::read_to_string(ui_dir().join(name)).unwrap()
}

#[test]
fn no_page_or_script_names_a_work_package_or_a_document() {
    for (name, text) in files() {
        if !(name.ends_with(".html") || name.ends_with(".js")) {
            continue;
        }
        // Comments are for the people who write the code; only what a person can read counts.
        let text: String = text
            .lines()
            .filter(|l| !l.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        for marker in ["OV", "OS", "WR", "PL"] {
            for (i, _) in text.match_indices(marker) {
                let after = text[i + marker.len()..].chars().next();
                let before = text[..i].chars().last();
                assert!(
                    !(after.is_some_and(|c| c.is_ascii_digit())
                        && !before.is_some_and(char::is_alphanumeric)),
                    "{name}: a package name at {marker}"
                );
            }
        }
        for marker in ["ADR-", "PRD-"] {
            assert!(!text.contains(marker), "{name}: {marker}");
        }
    }
}

#[test]
fn the_picker_leads_to_start_and_the_add_page_is_gone() {
    let index = text_of("index.html");
    assert!(index.contains("Set up or join"));
    assert!(index.contains("href=\"setup/index.html\""));
    assert!(!index.contains("add.html"));
    assert!(!ui_dir().join("add.html").exists());
    assert!(!text_of("shell.js").contains("add_instance"));
}

/// The text of a page with its white space collapsed (the pages are wrapped by the formatter).
fn flat(name: &str) -> String {
    text_of(name)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[test]
fn the_picker_follows_the_design_rows_menu_and_states() {
    let html = text_of("index.html");
    let js = text_of("shell.js");
    assert!(html.contains("data-page=\"index\""));
    assert!(html.contains("<main class=\"ob-fr-card\""));
    assert!(html.contains("ob-fr-brand"));
    assert!(html.contains("<h1>Your Wrapts</h1>"));
    assert!(html.contains("Set up or join"));
    assert!(html.contains("class=\"ob-fr-sl dk-rows\""));
    assert!(flat("index.html").contains(
        "No Wrapts yet. Set up Wrapt on this computer or join your team's Wrapt to start."
    ));
    for needle in [
        // One row: the name in bold, the tag of the local entry, the origin in a monospace line.
        "el('b', '', item.name)",
        "'On this Mac'",
        "'On this computer'",
        "'tag'",
        "'faint small dk-mono'",
        // The pills.
        "'Signed in'",
        "'Signed out'",
        "['idle', 'Starting']",
        "['run', 'Running']",
        "['done', 'Stopped']",
        "['bad', 'Not running']",
        // "Open" is off while the local server starts.
        "'Open'",
        "state === 'starting'",
        // The menu.
        "'More actions'",
        "'aria-haspopup', 'menu'",
        "'aria-expanded'",
        "'role', 'menu'",
        "'role', 'menuitem'",
        "'Change address'",
        "address.html?id=",
        "'Sign out'",
        "'Sign in'",
        "'Remove from list'",
        "'Remove Wrapt on '",
        // Escape and a click outside close it; the arrows move in it.
        "event.key === 'Escape'",
        "document.addEventListener('click'",
        "'ArrowDown'",
        "'ArrowUp'",
        // The commands.
        "invoke('list_instances'",
        "invoke('local_server_state'",
        "invoke('open_instance'",
        "invoke('start_sign_in'",
        "invoke('sign_out'",
        "invoke('remove_instance'",
        // The state is read while the picker is open.
        "setInterval",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
}

#[test]
fn the_list_is_a_screen_of_the_one_window_and_goes_back_to_the_wrapt_behind_it() {
    let html = text_of("index.html");
    let js = text_of("shell.js");
    assert!(html.contains("<button type=\"button\" id=\"back\""));
    for needle in [
        // "Back to <name>" for the entry the shell marks current, as text only.
        "items.find((item) => item.current)",
        "back.textContent = current ? '\\u2190 Back to ' + current.name : ''",
        // Back, Escape and the current entry's own "Open" bring it back without a reload.
        "invoke('show_current')",
        "$('back').addEventListener('click', backToCurrent)",
        "event.key !== 'Escape'",
        "item.current\n          ? backToCurrent()",
        // Nothing to go back to: the list is read again.
        "if (!shown) await renderList();",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
    assert!(!js.contains("back.innerHTML"));
}

#[test]
fn removing_the_local_wrapt_asks_first_and_only_the_confirm_button_removes() {
    let html = flat("index.html");
    let js = text_of("shell.js");
    assert!(text_of("index.html").contains("<dialog id=\"remove-local\""));
    assert!(html.contains("aria-labelledby=\"remove-local-title\""));
    for text in [
        "Remove Wrapt on this computer?",
        "Wrapt stops, and its data and files on this computer are deleted. This cannot be undone.",
        "If you moved it to a server, this also deletes the copy kept as a fallback before its 30 days end. Remove it only when the new Wrapt works for everyone. Your other Wrapt entries stay.",
        ">Cancel<",
        "Remove Wrapt on this computer",
    ] {
        assert!(html.contains(text), "{text}");
    }
    assert!(html.contains("class=\"btn dk-danger\""));
    // The design's words, with the name of this computer filled in by the script.
    for needle in [
        "'Remove Wrapt on ' + word + '?'",
        "' are deleted. This cannot be undone.'",
        "dialog.showModal()",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
    // The command is called from one place, with the confirmation, and not from the menu.
    assert_eq!(js.matches("invoke('remove_local_server'").count(), 1);
    assert!(js.contains("invoke('remove_local_server', { confirmed: true })"));
    let call = js.find("invoke('remove_local_server'").unwrap();
    let handler = js[..call].rfind("remove-local-ok").unwrap();
    assert!(
        call - handler < 600,
        "the call is in the confirm button's handler"
    );
    // The menu item only opens the dialog.
    let item = js.find("menuItem('Remove Wrapt on '").unwrap();
    assert!(js[item..item + 200].contains("askRemoveLocal"));
}

#[test]
fn change_address_follows_the_design_and_calls_one_command() {
    let html = flat("address.html");
    let js = text_of("shell.js");
    assert!(text_of("address.html").contains("data-page=\"address\""));
    assert!(text_of("address.html").contains("<main class=\"ob-fr-card\""));
    for text in [
        "Change the address",
        "Use this after Wrapt moved to a new address. You sign in again there.",
        "New address",
        "The address people use to reach it, for example https://wrapt.example.",
        "Wrapt on this computer keeps running in the background until you remove it or its copy expires. Its data stays on this computer.",
        "href=\"index.html\">Cancel<",
        "Check and change",
    ] {
        assert!(html.contains(text), "{text}");
    }
    for needle in [
        "'Change the address of ' + item.name",
        "invoke('repoint_instance', { id, address: input.value })",
        "index.html?notice=address_changed",
        "Address changed. Sign in again there.",
        "invoke('list_instances'",
        "textContent",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
    // The errors come from the shell, never from the page.
    assert!(!js.contains("Wrapt does not answer at this address."));
    assert!(!js.contains("Another entry already uses this address."));
    // The entry is found by its id in the list; the page puts no text of its address into itself.
    assert!(js.contains("items.find((i) => i.id === id)"));
    assert!(js.contains("encodeURIComponent(item.id)"));
}

#[test]
fn the_picker_offers_the_new_address_of_a_moved_entry_and_nothing_changes_without_a_click() {
    let js = text_of("shell.js");
    for needle in [
        "invoke('moved_instance', { id: item.id })",
        "'Moved to '",
        "'Use the new address'",
        "'Open the new address'",
        "' moved to '",
        ". Its copy here is deleted on ",
        "invoke('repoint_instance', { id: item.id, address: moved.moved_to })",
        "invoke('join_instance', { input: moved.moved_to })",
        "showNotice(NOTICES.address_changed)",
        "'Wrapt on ' + word",
        "'en-GB'",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
    // The note is built from text nodes, never from markup, and the answer is read in the
    // background: a failed read leaves the row as it is.
    let start = js.find("async function markMoved").unwrap();
    let body = &js[start..js[start..].find("\n  }\n").map_or(js.len(), |e| start + e)];
    assert!(!body.contains("innerHTML"));
    // The re-point is run only by a click handler.
    assert!(body.contains("addEventListener('click'"));
}

#[test]
fn the_runner_page_follows_the_design_and_calls_its_commands() {
    let html = flat("runner.html");
    let js = text_of("shell.js");
    assert!(text_of("runner.html").contains("data-page=\"runner\""));
    assert!(text_of("runner.html").contains("<main class=\"ob-fr-card\""));
    assert!(text_of("runner.html").contains("<script src=\"shell.js\"></script>"));
    // The removal's confirmation, `MODALS.dskRemove` of the design.
    assert!(text_of("runner.html").contains("<dialog id=\"remove-runner\""));
    // Pairing: the address, code and fingerprint box first, then the note that says what to do.
    let page = text_of("runner.html");
    assert!(page.find("id=\"box\"").unwrap() < page.find("id=\"note\"").unwrap());
    for text in [
        "Remove the runner?",
        "The virtual machine and every workspace in it are deleted. Threads that ran here cannot resume.",
        ">Cancel<",
        ">Remove runner<",
    ] {
        assert!(html.contains(text), "{text}");
    }
    // `dkRunner`: the words of each state.
    for needle in [
        "' as a runner'",
        "'Pair ' + w",
        "'This takes a few minutes the first time.'",
        "'The runner is ready to be paired.'",
        "'Address'",
        "'Port ' + v.port",
        "'Pairing code'",
        "'Fingerprint'",
        "'Copy'",
        "In Wrapt, an admin opens Admin, Runners, Add a machine, and types this address and code. The code works once and expires in 10 minutes.",
        "'Expires in '",
        "'Paired, waiting for confirmation'",
        "An admin must confirm this fingerprint in Wrapt before any thread runs here.",
        "'Runner on ' + w",
        "'Paired with'",
        "'Runs'",
        "'Stop runner'",
        "'Remove runner'",
        "'Start runner'",
        "Threads cannot run here while the runner is stopped.",
        "Not available in this build. A runner needs the thread image that comes with a release of Wrapt.",
        " needs Lima to run threads in a virtual machine.",
        "'Get Lima'",
        "'Try again'",
        "' as a runner'",
        "Nothing runs directly on ",
        "'Continue'",
    ] {
        assert!(js.contains(needle), "{needle}");
    }
    // The commands, each from one place; the removal only with the confirmation.
    for command in [
        "runner_state",
        "runner_prepare",
        "runner_stop",
        "runner_open_lima",
    ] {
        assert!(js.contains(&format!("'{command}'")), "{command}");
    }
    assert_eq!(js.matches("invoke('runner_remove'").count(), 1);
    assert!(js.contains("invoke('runner_remove', { confirmed: true })"));
    let call = js.find("invoke('runner_remove'").unwrap();
    let handler = js[..call].rfind("remove-runner-ok").unwrap();
    assert!(
        call - handler < 400,
        "the call is in the confirm button's handler"
    );
    // The state is read again every five seconds (and every second while the steps run), one
    // read at a time, and never on a computer where each read asks for a password.
    assert!(js.contains("const RUNNER_POLL_MS = 5000"));
    assert!(js.contains("view.auto_refresh"));
    assert!(js.contains("if (busy) return"));
    assert!(js.contains("clearTimeout(timer)"));
    // The code is copied on the click; where that is not allowed it is selected for the person.
    assert!(js.contains("navigator.clipboard.writeText"));
    assert!(js.contains("Select the code and copy it."));
    // Only the shell's own error texts and the page's own words reach the page.
    assert!(js.contains("textContent"));
    // Start leads to the page (the setup bundle; see below), with an existing runner's name.
    assert!(web_setup("AppSetup.tsx").contains("`Runner on ${here}`"));
}

#[test]
fn the_danger_buttons_use_the_error_colour_of_the_failed_page() {
    let css = text_of("shell.css");
    // The design: `.dsk-danger { color: var(--bad-ink); }`, the ink of the failed page's
    // note icon; the note's background is tinted with `--bad`, as in the design.
    let rule = css.find(".btn.primary.dk-danger {").unwrap();
    assert!(css[..rule].ends_with(".dk-danger,\n.btn.dk-danger,\n"));
    let body = &css[rule..rule + css[rule..].find('}').unwrap()];
    assert!(body.contains("color: var(--bad-ink)"), "{body}");
    assert!(!body.contains("font-weight"), "{body}");
    assert!(css.contains(".btn.primary.dk-danger"));
    let note = css.find(".conn-note.bad {").unwrap();
    assert!(css[note..note + 120].contains("color-mix(in oklab, var(--bad) 10%, var(--surface))"));
    let icon = css.find(".conn-note.bad > svg {").unwrap();
    assert!(css[icon..icon + 60].contains("color: var(--bad-ink)"));
}

/// `/* ... */` comments blanked out.
fn without_comments(css: &str) -> String {
    let mut out = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(start) = rest.find("/*") {
        out.push_str(&rest[..start]);
        let end = rest[start + 2..]
            .find("*/")
            .map_or(rest.len(), |e| start + 2 + e + 2);
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The custom properties declared directly in the first block after `selector` (searched from
/// `from`), with nested rules dropped and whitespace collapsed.
fn properties(
    css: &str,
    from: usize,
    selector: &str,
) -> std::collections::BTreeMap<String, String> {
    let at = from
        + css[from..]
            .find(selector)
            .unwrap_or_else(|| panic!("{selector}"));
    let open = at + css[at..].find('{').unwrap();
    let mut out = std::collections::BTreeMap::new();
    let (mut depth, mut seg) = (0usize, String::new());
    for c in css[open..].chars() {
        match c {
            '{' => {
                depth += 1;
                seg.clear();
            }
            '}' => {
                depth -= 1;
                seg.clear();
                if depth == 0 {
                    break;
                }
            }
            ';' if depth == 1 => {
                if let Some((name, value)) = seg.split_once(':') {
                    let name = name.trim();
                    if name.starts_with("--") {
                        let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                        out.insert(name.to_owned(), value);
                    }
                }
                seg.clear();
            }
            _ if depth == 1 => seg.push(c),
            _ => {}
        }
    }
    out
}

/// The light and dark palettes of a tokens file: light from `light`, dark merged over it.
type Palette = std::collections::BTreeMap<String, String>;
fn palettes(css: &str, dark_from: &str, dark: &str) -> (Palette, Palette) {
    let light = properties(css, 0, ":root {");
    let start = css.find(dark_from).unwrap_or_else(|| panic!("{dark_from}"));
    let mut merged = light.clone();
    merged.extend(properties(css, start, dark));
    (light, merged)
}

#[test]
fn the_pages_use_the_web_palette_in_light_and_dark() {
    // The design's colours reach the web app through `packages/ui/src/tokens.css` (ADR-0022, held
    // to the reference values by its parity test). The shell pages are plain files, so they carry
    // the values they use in `tokens.css`, and each value is the web token's, light and dark.
    let shell = without_comments(&text_of("tokens.css"));
    let web = without_comments(
        &std::fs::read_to_string(root().join("../../../packages/ui/src/tokens.css")).unwrap(),
    );
    let (shell_light, shell_dark) =
        palettes(&shell, "@media (prefers-color-scheme: dark)", ":root {");
    let (web_light, web_dark) = palettes(&web, ":root[data-theme='dark']", "{");
    assert!(shell_light.len() >= 20, "{shell_light:?}");
    for (theme, shell, web) in [
        ("light", &shell_light, &web_light),
        ("dark", &shell_dark, &web_dark),
    ] {
        for (name, value) in shell {
            assert_eq!(web.get(name), Some(value), "{theme} {name}");
        }
    }
    // The values the design's look depends on (soft lines, the card shadow, the blue accent).
    for name in [
        "--bg",
        "--surface",
        "--sunken",
        "--hover",
        "--fg",
        "--fg-2",
        "--fg-3",
        "--line",
        "--line-2",
        "--accent",
        "--accent-ink",
        "--primary",
        "--primary-hover",
        "--on-primary",
        "--good",
        "--good-ink",
        "--warn",
        "--warn-ink",
        "--bad",
        "--bad-ink",
        "--scrim",
        "--shadow",
    ] {
        assert!(shell_light.contains_key(name), "{name}");
    }
    // Only the palette lives there: no rule but the two roots.
    assert_eq!(shell.matches('{').count(), 3, "{shell}");
}

#[test]
fn every_page_loads_the_palette_before_its_styles_and_every_variable_is_defined() {
    for (name, text) in files() {
        if !name.ends_with(".html") {
            continue;
        }
        let tokens = text
            .find("<link rel=\"stylesheet\" href=\"tokens.css\" />")
            .unwrap_or_else(|| panic!("{name}: tokens.css"));
        let styles = text
            .find("<link rel=\"stylesheet\" href=\"shell.css\" />")
            .unwrap_or_else(|| panic!("{name}: shell.css"));
        assert!(tokens < styles, "{name}: tokens.css comes first");
    }
    let tokens = text_of("tokens.css");
    let css = text_of("shell.css");
    for part in css.split("var(").skip(1) {
        let name = part.split([')', ',']).next().unwrap().trim();
        assert!(
            tokens.contains(&format!("{name}:")) || css.contains(&format!("{name}:")),
            "{name} is not defined"
        );
    }
}

#[test]
fn system_colours_only_when_the_system_forces_its_colours() {
    // The look is the design's palette; a high-contrast setting (forced colours) gets the
    // system's colours instead.
    let css = without_comments(&text_of("shell.css"));
    let start = css
        .find("@media (forced-colors: active) {")
        .expect("a forced-colours block");
    let open = start + css[start..].find('{').unwrap();
    let mut depth = 0usize;
    let mut end = open;
    for (i, c) in css[open..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    end = open + i;
                    break;
                }
            }
            _ => {}
        }
    }
    let forced = &css[start..end];
    let outside = format!("{}{}", &css[..start], &css[end..]);
    let system = [
        "Canvas",
        "CanvasText",
        "ButtonFace",
        "ButtonText",
        "ButtonBorder",
        "GrayText",
        "AccentColor",
        "AccentColorText",
        "LinkText",
        "Highlight",
        "HighlightText",
        "Field",
        "FieldText",
    ];
    for word in system {
        for (i, _) in outside.match_indices(word) {
            let before = outside[..i].chars().next_back().unwrap_or(' ');
            let after = outside[i + word.len()..].chars().next().unwrap_or(' ');
            assert!(
                before.is_alphanumeric()
                    || before == '-'
                    || after.is_alphanumeric()
                    || after == '-',
                "{word} outside the forced-colours block"
            );
        }
    }
    for mapping in ["--bg: Canvas;", "--fg: CanvasText;", "--line: CanvasText;"] {
        assert!(forced.contains(mapping), "{mapping}");
    }
    // The card, the menu and the dialog carry the design's shadow; the dialog's backdrop its scrim.
    for (rule, value) in [
        (".ob-fr-card {", "box-shadow: var(--shadow)"),
        (".dk-menu {", "box-shadow: var(--shadow)"),
        (".modal {", "box-shadow: var(--shadow)"),
        (".modal::backdrop {", "background: var(--scrim)"),
    ] {
        let at = css.find(rule).unwrap_or_else(|| panic!("{rule}"));
        let body = &css[at..at + css[at..].find('}').unwrap()];
        assert!(body.contains(value), "{rule} {value}");
    }
}

// --- The setup screens: the web app's own, bundled (ADR-0130 section 3) ---

fn web_setup(name: &str) -> String {
    std::fs::read_to_string(root().join("../../web/src/shell/setup/app").join(name)).unwrap()
}

#[test]
fn the_setup_bundle_is_local_and_as_strict_as_the_other_pages() {
    let html = std::fs::read_to_string(ui_dir().join(SETUP_FILE))
        .expect("the setup screens are not built: run `pnpm --filter web build:app`");
    let policy = |text: &str| {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let at = text.find("content=\"default-src").expect("a policy");
        text[at..].split('"').nth(1).unwrap().to_owned()
    };
    // The policy of every page, with the app's own fonts.
    let expected = policy(&text_of("index.html")).replace(
        "img-src 'self' data:",
        "font-src 'self'; img-src 'self' data:",
    );
    assert_eq!(policy(&html), expected);
    assert!(!html.contains("<script>") && !html.contains("style=\""));
    let dir = ui_dir().join("setup");
    let mut files = 0;
    for attr in ["href=\"", "src=\""] {
        for part in html.split(attr).skip(1) {
            let target = part.split('"').next().unwrap();
            assert!(target.starts_with("./"), "{target} is not beside the page");
            assert!(dir.join(target).is_file(), "{target} does not exist");
            files += 1;
        }
    }
    assert_eq!(files, 2, "one script and one style sheet");
}

#[test]
fn the_old_setup_pages_are_gone() {
    for old in [
        "start.html",
        "join.html",
        "setup-include.html",
        "setup-ai.html",
        "starting.html",
        "server-failed.html",
    ] {
        assert!(!ui_dir().join(old).exists(), "{old}");
    }
    let js = text_of("shell.js");
    for command in ["begin_local_setup", "connect_ai_tool", "start_options"] {
        assert!(
            !js.contains(command),
            "{command} has one caller: the setup bundle"
        );
    }
}

#[test]
fn the_setup_screens_call_only_commands_granted_to_the_local_pages() {
    let host = web_setup("host.ts");
    let granted = std::fs::read_to_string(root().join("capabilities/main.json")).unwrap();
    let mut called = Vec::new();
    for call in ["ask('", "run('"] {
        for part in host.split(call).skip(1) {
            called.push(part.split('\'').next().unwrap().to_owned());
        }
    }
    assert!(called.len() >= 14, "{called:?}");
    for command in &called {
        let permission = format!("\"allow-{}\"", command.replace('_', "-"));
        assert!(granted.contains(&permission), "{command} is not granted");
    }
}

#[test]
fn the_setup_screens_know_every_query_the_shell_opens_them_with() {
    let app = web_setup("AppSetup.tsx");
    for page in [
        Page::Join { origin: None },
        Page::Starting,
        Page::ServerFailed,
    ] {
        let url = page.relative_url();
        let at = url.split("at=").nth(1).unwrap();
        assert!(app.contains(&format!("at === '{at}'")), "{url}");
    }
    assert!(app.contains("params.get('origin')"));
    // The ways out of the bundle, which stands in a folder of its own.
    let host = web_setup("host.ts");
    for page in ["../runner.html", "../index.html"] {
        assert!(host.contains(&format!("assign('{page}')")), "{page}");
        assert!(ui_dir().join("setup").join(page).is_file(), "{page}");
    }
}

// --- Words ---

/// The script without its comment lines: what a person can read.
fn readable(text: &str) -> String {
    text.lines()
        .filter(|l| {
            let t = l.trim_start();
            !t.starts_with("//") && !t.starts_with("/*") && !t.starts_with('*')
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn no_page_names_the_database() {
    for (name, text) in files() {
        if !(name.ends_with(".html") || name.ends_with(".js")) {
            continue;
        }
        let text = readable(&text).to_ascii_lowercase();
        assert!(!text.contains("database"), "{name} names the database");
    }
}
