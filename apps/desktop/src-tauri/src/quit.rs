//! What the app does when something would end it. No Tauri types: `app.rs` maps its run events to
//! an [`Ending`] and gives the [`QuitHost`] calls to the exit and the local server.
//!
//! Every way to quit stops the local server in order before the process ends: the server releases
//! its leases, revokes the local runner's tokens and stops its sandboxes while its PostgreSQL still
//! runs, and the next start finds the home free.
//!
//! * The tray's Quit asks for an exit with a code. The first ask is held back while the server
//!   stops (SIGTERM, up to 40 s, then a kill of its process group); the exit is then asked for
//!   again and goes ahead.
//! * On macOS, ⌘Q, the app menu's Quit, the Dock's Quit, a quit Apple Event (`osascript … quit`)
//!   and log out, restart or shut down never ask for an exit: AppKit's `applicationWillTerminate`
//!   reaches the app as [`Ending::Exit`], and the process ends as soon as the handler returns. So
//!   the handler stops the server itself and waits for it on the main thread. The window stays on
//!   the screen, unresponsive, until then (usually about a second): AppKit puts no change on the
//!   screen while its main thread waits.

use std::sync::atomic::{AtomicBool, Ordering};

/// The events that can end the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ending {
    /// An exit was asked for without a code: the last window closed.
    WindowsClosed,
    /// An exit with this code was asked for (the tray's Quit).
    ExitAsked(i32),
    /// The process ends when the handler returns.
    Exit,
}

/// What the quit needs from the app.
pub trait QuitHost {
    /// Holds back the exit that was asked for (the app and the server keep running).
    fn keep_running(&self);
    /// Stops the local server in the background, then asks for the exit with `code` again.
    fn stop_server_then_exit(&self, code: i32);
    /// Stops the local server in order and returns only once it has stopped, also when a stop is
    /// already under way (bounded by the stop: SIGTERM, 40 s, then kill).
    fn stop_server_and_wait(&self);
}

/// The quit of one app run.
#[derive(Debug, Default)]
pub struct Quit {
    /// An asked-for exit is stopping the server: the next ask goes ahead.
    stopping: AtomicBool,
}

impl Quit {
    /// Handles one ending.
    pub fn on_ending(&self, ending: Ending, host: &impl QuitHost) {
        match ending {
            // The tray keeps the app alive when the last window closes.
            Ending::WindowsClosed => host.keep_running(),
            Ending::ExitAsked(code) => {
                if !self.stopping.swap(true, Ordering::SeqCst) {
                    host.keep_running();
                    host.stop_server_then_exit(code);
                }
            }
            // A stop that already ran returns at once; one under way is waited for.
            Ending::Exit => host.stop_server_and_wait(),
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[derive(Default)]
    struct Recorded(Mutex<Vec<String>>);

    impl Recorded {
        fn calls(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    impl QuitHost for Recorded {
        fn keep_running(&self) {
            self.0.lock().unwrap().push("keep_running".to_owned());
        }
        fn stop_server_then_exit(&self, code: i32) {
            self.0
                .lock()
                .unwrap()
                .push(format!("stop_server_then_exit {code}"));
        }
        fn stop_server_and_wait(&self) {
            self.0
                .lock()
                .unwrap()
                .push("stop_server_and_wait".to_owned());
        }
    }

    /// ⌘Q, the Dock's Quit, a quit Apple Event and log out reach the app only as `Exit`: the
    /// server stops there, and the handler waits for it before the process ends.
    #[test]
    fn the_end_of_the_app_stops_the_server_and_waits_for_it() {
        let (quit, host) = (Quit::default(), Recorded::default());
        quit.on_ending(Ending::Exit, &host);
        assert_eq!(host.calls(), ["stop_server_and_wait"]);
    }

    #[test]
    fn closing_the_last_window_keeps_the_app_and_the_server_running() {
        let (quit, host) = (Quit::default(), Recorded::default());
        quit.on_ending(Ending::WindowsClosed, &host);
        quit.on_ending(Ending::WindowsClosed, &host);
        assert_eq!(host.calls(), ["keep_running", "keep_running"]);
    }

    /// The tray's Quit: the exit waits for the server's stop, is asked for again and goes ahead,
    /// and the end then finds nothing left to stop.
    #[test]
    fn the_trays_quit_stops_the_server_first_then_exits() {
        let (quit, host) = (Quit::default(), Recorded::default());
        quit.on_ending(Ending::ExitAsked(0), &host);
        assert_eq!(host.calls(), ["keep_running", "stop_server_then_exit 0"]);
        quit.on_ending(Ending::ExitAsked(0), &host);
        quit.on_ending(Ending::Exit, &host);
        assert_eq!(
            host.calls(),
            [
                "keep_running",
                "stop_server_then_exit 0",
                "stop_server_and_wait"
            ]
        );
    }
}
