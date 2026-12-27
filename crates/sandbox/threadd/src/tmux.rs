//! The persistent tmux server and its independent viewer sessions.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;

use tokio::sync::Mutex;
use wrapt_tunnel_api::TunnelIdentity;

use crate::{Error, Settings, State, state::Pane};

/// At most this many shell windows (console tabs) are open at once (OS5c-3, product decision).
pub const MAX_SHELLS: usize = 8;

/// A console tab a viewer may close: `shell` or `shell-N` (N >= 2, as threadd names them).
#[must_use]
pub fn is_shell(name: &str) -> bool {
    name == "shell"
        || name.strip_prefix("shell-").is_some_and(|n| {
            !n.is_empty()
                && !n.starts_with('0')
                && n.bytes().all(|b| b.is_ascii_digit())
                && n.parse::<u32>().is_ok_and(|n| n >= 2)
        })
}

/// All tmux invocations share this socket and privilege boundary. Never kills the server.
#[derive(Clone)]
pub struct Tmux {
    socket: PathBuf,
    workdir: PathBuf,
    user: Option<String>,
    session: String,
    bootstrap: Arc<Mutex<()>>,
    /// Serializes opening and closing windows, so two viewers never get one name and a setup
    /// window is never closed while its run starts.
    windows: Arc<Mutex<()>>,
}

impl Tmux {
    pub(crate) fn user(&self) -> Option<&str> {
        self.user.as_deref()
    }

    /// Builds tmux commands for a validated thread key; root on Linux defaults to user dev.
    ///
    /// # Errors
    /// Returns an error for a noncanonical thread key or empty explicit user.
    pub fn new(settings: &Settings, thread_key: &str) -> Result<Self, Error> {
        TunnelIdentity::new("validation", thread_key, "validation")?;
        let user = settings.tmux_user.clone().or_else(|| {
            std::fs::read_to_string("/proc/self/status")
                .ok()
                .and_then(|s| crate::cli::user_from_status(&s).map(str::to_owned))
        });
        if user.as_deref() == Some("") {
            return Err(Error::Message("empty tmux user".into()));
        }
        Ok(Self {
            socket: settings.tmux_socket.clone(),
            workdir: settings.workdir.clone(),
            user,
            session: thread_key.to_ascii_lowercase(),
            bootstrap: Arc::new(Mutex::new(())),
            windows: Arc::new(Mutex::new(())),
        })
    }

    /// The persistent base session name.
    #[must_use]
    pub fn session(&self) -> &str {
        &self.session
    }

    /// Grouped session name allocated for one gateway stream.
    #[must_use]
    pub fn viewer_session(&self, stream_id: u64) -> String {
        format!("{}_v{stream_id}", self.session)
    }

    /// Command prefix for every tmux operation, also used by recorder pipe-pane commands.
    #[must_use]
    pub fn command_argv(&self) -> Vec<OsString> {
        let mut args = Vec::new();
        if let Some(user) = &self.user {
            args.extend([
                "setpriv".into(),
                format!("--reuid={user}").into(),
                format!("--regid={user}").into(),
                "--init-groups".into(),
            ]);
        }
        args.extend([
            "tmux".into(),
            "-f".into(),
            "/dev/null".into(),
            "-S".into(),
            self.socket.clone().into_os_string(),
        ]);
        args
    }

    pub(crate) fn command(&self) -> tokio::process::Command {
        let argv = self.command_argv();
        let mut cmd = tokio::process::Command::new(&argv[0]);
        cmd.args(&argv[1..]).env_remove("TMUX").kill_on_drop(true);
        cmd
    }

    /// Runs a tmux command without a shell, returning stdout. Every command uses setpriv when
    /// configured; the recorder can use this rather than bypassing the privilege boundary.
    ///
    /// # Errors
    /// Returns I/O failures and nonzero tmux exits (with stderr).
    pub async fn run<I, S>(&self, args: I) -> Result<String, Error>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<OsStr>,
    {
        let output = self
            .command()
            .args(args)
            .stdin(Stdio::null())
            .output()
            .await?;
        if !output.status.success() {
            return Err(Error::Message(format!(
                "tmux: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// Creates the base session and its one initial window, `agent`, only when missing (shells
    /// are opened as console tabs, the setup window by its run). Existing windows, pane processes
    /// and options are preserved, including after a tunnel reconnect.
    ///
    /// # Errors
    /// Returns tmux failures or an unavailable workdir/socket directory.
    pub async fn bootstrap(&self) -> Result<(), Error> {
        let _guard = self.bootstrap.lock().await;
        let target = format!("={}:", self.session);
        if self
            .command()
            .args(["has-session", "-t", &format!("={}", self.session)])
            .stdin(Stdio::null())
            .output()
            .await?
            .status
            .success()
        {
            return Ok(());
        }
        // history-limit must precede the first pane's creation, not just later windows.
        let args: Vec<OsString> = [
            "set-option",
            "-g",
            "history-limit",
            "50000",
            ";",
            "new-session",
            "-d",
            "-s",
            &self.session,
            "-n",
            "agent",
            "-c",
        ]
        .into_iter()
        .map(OsString::from)
        .chain([self.workdir.clone().into_os_string()])
        .collect();
        self.run(args).await?;
        for (name, value) in [
            ("history-limit", "50000"),
            ("window-size", "latest"),
            ("aggressive-resize", "on"),
            ("status", "off"),
        ] {
            // set-option resolves a window target even for session options. The trailing
            // colon makes the exact session prefix valid for both option scopes.
            self.run(["set-option", "-t", &target, name, value]).await?;
            if matches!(name, "window-size" | "aggressive-resize") {
                // Window defaults also apply to shell, setup and later user-created windows.
                self.run(["set-option", "-g", name, value]).await?;
            }
        }
        Ok(())
    }

    /// Window ids and names of the base session, in index order.
    async fn windows(&self) -> Result<Vec<(String, String)>, Error> {
        let text = self
            .run([
                "list-windows",
                "-t",
                &format!("={}", self.session),
                "-F",
                "#{window_id}\t#{window_name}",
            ])
            .await?;
        Ok(text
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(id, name)| (id.to_owned(), name.to_owned()))
            .collect())
    }

    /// A new window in the workspace, detached; returns its id.
    async fn new_window(&self, name: &str, command: &[OsString]) -> Result<String, Error> {
        let target = format!("={}:", self.session);
        let mut args: Vec<OsString> = [
            "new-window",
            "-d",
            "-P",
            "-F",
            "#{window_id}",
            "-t",
            &target,
            "-n",
            name,
            "-c",
        ]
        .into_iter()
        .map(OsString::from)
        .collect();
        args.push(self.workdir.clone().into_os_string());
        args.extend(command.iter().cloned());
        Ok(self.run(args).await?.trim().to_owned())
    }

    /// Opens a console tab: a shell window named `shell`, else `shell-N` with the smallest free
    /// N >= 2, in the workspace. `None` when [`MAX_SHELLS`] shells are open already.
    ///
    /// # Errors
    /// Returns tmux failures.
    pub async fn open_shell(&self) -> Result<Option<String>, Error> {
        self.bootstrap().await?;
        let _guard = self.windows.lock().await;
        let windows = self.windows().await?;
        let taken = |name: &str| windows.iter().any(|(_, n)| n == name);
        if windows.iter().filter(|(_, n)| is_shell(n)).count() >= MAX_SHELLS {
            return Ok(None);
        }
        let name = if taken("shell") {
            (2..)
                .map(|n| format!("shell-{n}"))
                .find(|name| !taken(name))
                .unwrap_or_else(|| "shell-2".into())
        } else {
            "shell".into()
        };
        self.new_window(&name, &[]).await?;
        Ok(Some(name))
    }

    /// Closes a console tab: a shell window, or `setup` when no setup run is in progress.
    /// `agent` and any other name are refused. Returns whether a window was closed.
    ///
    /// # Errors
    /// Returns tmux failures.
    pub async fn close_window(&self, name: &str, state: &State) -> Result<bool, Error> {
        let _guard = self.windows.lock().await;
        let setup = name == "setup";
        if !is_shell(name) && !(setup && state.status().setup != "running") {
            return Ok(false);
        }
        let Some((id, _)) = self.windows().await?.into_iter().find(|(_, n)| n == name) else {
            return Ok(false);
        };
        self.run(["kill-window", "-t", &format!("={}:{id}", self.session)])
            .await?;
        if setup {
            state.set_setup("");
        }
        Ok(true)
    }

    /// Starts a setup run in the `setup` window: creates the window when it is missing, else
    /// replaces its process. The window stays when the run's process ends (a failure's output
    /// stays readable); [`Self::finish_setup`] removes it after a success.
    ///
    /// # Errors
    /// Returns tmux failures.
    pub async fn start_setup(&self, command: Vec<OsString>, state: &State) -> Result<(), Error> {
        self.bootstrap().await?;
        let _guard = self.windows.lock().await;
        let existing = self
            .windows()
            .await?
            .into_iter()
            .find(|(_, n)| n == "setup");
        let id = match existing {
            Some((id, _)) => id,
            // A shell holds the new window until remain-on-exit is set, so a run that ends at
            // once cannot close it first.
            None => self.new_window("setup", &[]).await?,
        };
        let target = format!("={}:{id}", self.session);
        self.run(["set-option", "-w", "-t", &target, "remain-on-exit", "on"])
            .await?;
        let mut args: Vec<OsString> = ["respawn-window", "-k", "-t", &target, "--"]
            .into_iter()
            .map(OsString::from)
            .collect();
        args.extend(command);
        self.run(args).await?;
        state.set_setup("running");
        Ok(())
    }

    /// Ends a setup run: after a success its window goes, after a failure it stays until the
    /// owner closes it.
    ///
    /// # Errors
    /// Returns tmux failures.
    pub async fn finish_setup(&self, success: bool, state: &State) -> Result<(), Error> {
        let _guard = self.windows.lock().await;
        if !success {
            state.set_setup("failed");
            return Ok(());
        }
        state.set_setup("");
        if let Some((id, _)) = self
            .windows()
            .await?
            .into_iter()
            .find(|(_, n)| n == "setup")
        {
            self.run(["kill-window", "-t", &format!("={}:{id}", self.session)])
                .await?;
        }
        Ok(())
    }

    /// A grouped session for one viewer, showing `window`, or `agent` when that window is gone
    /// (a reconnect to a tab that was closed meanwhile). Returns the session and the window shown.
    pub(crate) async fn create_viewer(
        &self,
        id: u64,
        window: &str,
    ) -> Result<(String, String), Error> {
        self.bootstrap().await?;
        let name = self.viewer_session(id);
        self.run([
            "new-session",
            "-d",
            "-t",
            &format!("={}", self.session),
            "-s",
            &name,
        ])
        .await?;
        // Grouped sessions share windows, but have their own session options. A status
        // line would steal a row from this viewer's PTY and violate the sizing contract.
        self.run(["set-option", "-t", &format!("={name}:"), "status", "off"])
            .await?;
        let shown = match self.select_window(&name, window).await {
            Ok(()) => window.to_owned(),
            Err(_) if window != "agent" => match self.select_window(&name, "agent").await {
                Ok(()) => "agent".to_owned(),
                Err(error) => {
                    self.kill_viewer(id).await;
                    return Err(error);
                }
            },
            Err(error) => {
                self.kill_viewer(id).await;
                return Err(error);
            }
        };
        Ok((name, shown))
    }

    /// Removes viewer sessions (`<session>_v<digits>`) that a previous threadd process left
    /// behind. Viewer sessions are no longer `destroy-unattached` (tmux 3.4 crashes the server
    /// when it destroys one during a detach), so a threadd that died with viewers open would
    /// otherwise leak them. Call it only at start: no viewer of this process exists yet. The
    /// thread's own session and any other name are never touched.
    pub(crate) async fn remove_stale_viewers(&self) {
        let Ok(names) = self.run(["list-sessions", "-F", "#{session_name}"]).await else {
            return;
        };
        let prefix = format!("{}_v", self.session);
        for name in names.lines() {
            let is_viewer = name
                .strip_prefix(&prefix)
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()));
            if is_viewer {
                let _ = self.run(["kill-session", "-t", &format!("={name}")]).await;
            }
        }
    }

    pub(crate) async fn kill_viewer(&self, id: u64) {
        let _ = self
            .run([
                "kill-session",
                "-t",
                &format!("={}", self.viewer_session(id)),
            ])
            .await;
    }

    pub(crate) async fn select_window(&self, session: &str, name: &str) -> Result<(), Error> {
        let windows = self
            .run([
                "list-windows",
                "-t",
                &format!("={session}"),
                "-F",
                "#{window_id}\t#{window_name}",
            ])
            .await?;
        let id = windows
            .lines()
            .filter_map(|s| s.split_once('\t'))
            .find(|(_, n)| *n == name)
            .map(|(id, _)| id)
            .ok_or_else(|| Error::Message(format!("unknown tmux window {name}")))?;
        self.run(["select-window", "-t", &format!("={session}:{id}")])
            .await?;
        Ok(())
    }

    pub(crate) async fn snapshot(&self) -> Result<(Vec<String>, Vec<Pane>), Error> {
        let target = format!("={}", self.session);
        let windows = self
            .run([
                "list-windows",
                "-t",
                &target,
                "-F",
                "#{window_index}\t#{window_name}",
            ])
            .await?;
        let mut windows: Vec<(u32, String)> = windows
            .lines()
            .filter_map(|s| s.split_once('\t'))
            .filter_map(|(index, name)| Some((index.parse().ok()?, name.to_owned())))
            .collect();
        windows.sort_by_key(|(index, _)| *index);
        let panes = self
            .run([
                "list-panes",
                "-s",
                "-t",
                &target,
                "-F",
                "#{pane_id}\t#{window_index}\t#{pane_width}\t#{pane_height}\t#{window_name}",
            ])
            .await?;
        let panes = panes
            .lines()
            .filter_map(|s| {
                let mut fields = s.splitn(5, '\t');
                Some(Pane {
                    id: fields.next()?.into(),
                    window_index: fields.next()?.parse().ok()?,
                    cols: fields.next()?.parse().ok()?,
                    rows: fields.next()?.parse().ok()?,
                    window: fields.next()?.into(),
                })
            })
            .collect();
        Ok((windows.into_iter().map(|(_, name)| name).collect(), panes))
    }
}
