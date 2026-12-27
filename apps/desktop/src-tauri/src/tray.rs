//! The tray: the instance list, "Manage Wrapts…" (the list, in the app window) and "Quit".

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager as _, Wry};

use crate::app::{AppShell, dispatch_open, dispatch_sign_in, dispatch_sign_out};
use crate::shell::InstanceView;
use std::sync::Arc;

const TRAY_ID: &str = "main";
const OPEN: &str = "open:";
const SIGN_IN: &str = "signin:";
const SIGN_OUT: &str = "signout:";
const MANAGE: &str = "manage";
const QUIT: &str = "quit";

/// What a menu entry does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrayAction {
    Open(String),
    SignIn(String),
    SignOut(String),
    Manage,
    Quit,
}

#[must_use]
pub fn open_id(instance_id: &str) -> String {
    format!("{OPEN}{instance_id}")
}

#[must_use]
pub fn sign_in_id(instance_id: &str) -> String {
    format!("{SIGN_IN}{instance_id}")
}

#[must_use]
pub fn sign_out_id(instance_id: &str) -> String {
    format!("{SIGN_OUT}{instance_id}")
}

/// The entries of one instance's submenu as (menu id, label): "Sign out" only with a token.
#[must_use]
pub fn instance_entries(instance_id: &str, signed_in: bool) -> Vec<(String, &'static str)> {
    let mut entries = vec![
        (open_id(instance_id), "Open"),
        (sign_in_id(instance_id), "Sign in"),
    ];
    if signed_in {
        entries.push((sign_out_id(instance_id), "Sign out"));
    }
    entries
}

/// Reads a menu id back into an action; unknown ids are `None`.
#[must_use]
pub fn parse_menu_id(id: &str) -> Option<TrayAction> {
    if let Some(rest) = id.strip_prefix(OPEN) {
        return Some(TrayAction::Open(rest.to_owned()));
    }
    if let Some(rest) = id.strip_prefix(SIGN_IN) {
        return Some(TrayAction::SignIn(rest.to_owned()));
    }
    if let Some(rest) = id.strip_prefix(SIGN_OUT) {
        return Some(TrayAction::SignOut(rest.to_owned()));
    }
    match id {
        MANAGE => Some(TrayAction::Manage),
        QUIT => Some(TrayAction::Quit),
        _ => None,
    }
}

fn build_menu(app: &AppHandle<Wry>, instances: &[InstanceView]) -> tauri::Result<Menu<Wry>> {
    let menu = Menu::new(app)?;
    for instance in instances {
        let submenu = Submenu::new(app, &instance.name, true)?;
        for (id, label) in instance_entries(&instance.id, instance.signed_in) {
            submenu.append(&MenuItem::with_id(app, id, label, true, None::<&str>)?)?;
        }
        menu.append(&submenu)?;
    }
    if !instances.is_empty() {
        menu.append(&PredefinedMenuItem::separator(app)?)?;
    }
    menu.append(&MenuItem::with_id(
        app,
        MANAGE,
        "Manage Wrapts…",
        true,
        None::<&str>,
    )?)?;
    menu.append(&MenuItem::with_id(app, QUIT, "Quit", true, None::<&str>)?)?;
    Ok(menu)
}

/// Creates the tray icon.
///
/// # Errors
/// A Tauri error when the menu or the icon cannot be made.
pub fn install(app: &AppHandle<Wry>, instances: &[InstanceView]) -> tauri::Result<()> {
    let menu = build_menu(app, instances)?;
    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("Wrapt")
        .menu(&menu)
        .on_menu_event(|app, event| {
            let Some(action) = parse_menu_id(event.id().as_ref()) else {
                return;
            };
            let Some(shell) = app.try_state::<Arc<AppShell>>().map(|s| Arc::clone(&s)) else {
                return;
            };
            match action {
                TrayAction::Open(id) => dispatch_open(&shell, id),
                TrayAction::SignIn(id) => dispatch_sign_in(&shell, id),
                TrayAction::SignOut(id) => dispatch_sign_out(&shell, id),
                TrayAction::Manage => shell.show_switcher(),
                TrayAction::Quit => app.exit(0),
            }
        });
    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// The tooltip for an unread count.
#[must_use]
pub fn tooltip(unread: u32) -> String {
    if unread == 0 {
        "Wrapt".to_owned()
    } else {
        format!("Wrapt ({unread} unread)")
    }
}

/// Shows the unread count in the tray tooltip. A no-op where the platform has no tooltip.
pub fn set_unread(app: &AppHandle<Wry>, unread: u32) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(tooltip(unread)));
    }
}

/// Rebuilds the tray menu after the list changed.
pub fn refresh(app: &AppHandle<Wry>, instances: &[InstanceView]) {
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return;
    };
    if let Ok(menu) = build_menu(app, instances) {
        let _ = tray.set_menu(Some(menu));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip() {
        let id = "0190a1b2-0000-4000-8000-000000000001";
        assert_eq!(
            parse_menu_id(&open_id(id)),
            Some(TrayAction::Open(id.into()))
        );
        assert_eq!(
            parse_menu_id(&sign_in_id(id)),
            Some(TrayAction::SignIn(id.into()))
        );
        assert_eq!(
            parse_menu_id(&sign_out_id(id)),
            Some(TrayAction::SignOut(id.into()))
        );
        assert_eq!(sign_out_id(id), format!("signout:{id}"));
        assert_eq!(parse_menu_id("manage"), Some(TrayAction::Manage));
        assert_eq!(parse_menu_id("quit"), Some(TrayAction::Quit));
    }

    #[test]
    fn the_tooltip_shows_the_unread_count() {
        assert_eq!(tooltip(0), "Wrapt");
        assert_eq!(tooltip(7), "Wrapt (7 unread)");
    }

    #[test]
    fn unknown_ids_do_nothing() {
        assert_eq!(parse_menu_id(""), None);
        assert_eq!(parse_menu_id("delete:x"), None);
        assert_eq!(parse_menu_id("Quit"), None);
    }

    #[test]
    fn sign_out_is_offered_only_for_an_instance_with_a_token() {
        let id = "0190a1b2-0000-4000-8000-000000000001";
        let signed_in = instance_entries(id, true);
        let labels: Vec<&str> = signed_in.iter().map(|(_, label)| *label).collect();
        assert_eq!(labels, ["Open", "Sign in", "Sign out"]);
        assert_eq!(signed_in[2].0, sign_out_id(id));
        let signed_out = instance_entries(id, false);
        let labels: Vec<&str> = signed_out.iter().map(|(_, label)| *label).collect();
        assert_eq!(labels, ["Open", "Sign in"]);
    }
}
