//! Wrapt desktop shell. Pure-logic modules carry no Tauri types.

pub mod ai_tools;
pub mod allowance;
pub mod api;
pub mod app;
pub mod backoff;
pub mod capabilities;
pub mod click;
pub mod commands;
pub mod datadir;
pub mod deeplink;
pub mod external;
pub mod feed;
pub mod instances;
pub mod join;
pub mod lima;
pub mod localserver;
pub mod login;
pub mod moved;
pub mod nav;
pub mod notified;
pub mod notify;
pub mod notifytext;
pub mod origin;
pub mod pages;
pub mod pkce;
pub mod quit;
pub mod reconcile;
pub mod runnermode;
pub mod runnersys;
pub mod screen;
pub mod shell;
pub mod start;
pub mod supervisor;
pub mod tokens;
pub mod tray;
pub mod version;
pub mod watcher;
pub mod windows;

/// Starts the app.
pub fn run() {
    app::run();
}
